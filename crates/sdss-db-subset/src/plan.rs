//! How each table is subset and copied, the SQL statements, and the checks run against
//! both databases before anything is copied.

use std::collections::BTreeMap;

use anyhow::Context;
use sdss_db::catalog::{Column, ColumnDiff, primary_key, table_columns};
use sdss_db::postgres::Client;
use sdss_db::{TableName, quote_ident};

use crate::chunks::CatalogidRange;
use crate::config::{Config, Mode, TableConfig};
use crate::create::TableDdl;
use crate::relations::{Relation, relations};

/// Name of the temporary table on the destination that receives the subset.
const STAGING: &str = "sdss_db_subset_staging";

/// Rows of the temporary table above which nested loops are disabled for the insert
/// (see [`Plan::insert_settings_sql`]).
pub const NESTLOOP_THRESHOLD: u64 = 100_000;

/// How the rows to copy are selected on the source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Subset {
    /// All the rows, or with `filter` those for which this SQL condition is true.
    All { filter: Option<String> },
    /// Rows whose `catalogid` is in `target`.
    Catalogid { target: TableName },
    /// Rows whose `left` column matches the `right` column of a row of `join` in the
    /// subset `parent` (the subset of `join` itself).
    Join {
        join: TableName,
        left: String,
        right: String,
        parent: Box<Subset>,
    },
}

impl Subset {
    /// The table whose catalogids ultimately define the subset, or `None` if all the
    /// rows (of the table, or of the tables it joins with) are copied.
    pub fn target(&self) -> Option<&TableName> {
        match self {
            Self::All { .. } => None,
            Self::Catalogid { target } => Some(target),
            Self::Join { parent, .. } => parent.target(),
        }
    }

    /// The joins and the condition that select the rows of the table aliased `alias`
    /// for the catalogids in `range`: `JOIN` clauses to append to its `FROM` (empty if
    /// none) and the `WHERE` condition, or `None` to select all the rows. `depth` numbers
    /// the aliases of the join tables.
    ///
    /// The join tables are joined to the table, rather than matched with `IN`, so that
    /// the lookups of the rows of the table run in the parallel workers. With `IN`,
    /// PostgreSQL removes the duplicate values of the join column above the `Gather`, and
    /// then looks up the rows of the table in a single process. A row of the table that
    /// matches several rows of the join tables is then selected once for each, and the
    /// duplicates are removed when inserting (see [`Plan::insert_sql`]).
    ///
    /// The range is applied both to the target table and to the `catalogid` column that
    /// is matched with it, so that indexes on the latter can be used. Without a target
    /// table the range is always [`CatalogidRange::ALL`].
    ///
    /// The filter of an `all` subset is written by the user with unqualified column
    /// names. It is the `WHERE` condition of the table itself, which has no joins; a join
    /// table with a filter is joined as a subquery that applies it, so that its columns
    /// can't be confused with those of the other tables.
    fn joins_and_condition(
        &self,
        alias: &str,
        range: &CatalogidRange,
        depth: usize,
    ) -> (String, Option<String>) {
        match self {
            Self::All { filter } => (
                String::new(),
                filter.as_ref().map(|f| format!("({f})")),
            ),
            Self::Catalogid { target } => {
                let mut catalogids = format!("SELECT t.catalogid FROM {} AS t", target.quoted());
                if let Some(condition) = range.condition("t.catalogid") {
                    catalogids.push_str(&format!(" WHERE {condition}"));
                }
                let mut condition = format!("{alias}.catalogid IN ({catalogids})");
                if let Some(in_range) = range.condition(&format!("{alias}.catalogid")) {
                    condition.push_str(&format!(" AND {in_range}"));
                }
                (String::new(), Some(condition))
            }
            Self::Join {
                join,
                left,
                right,
                parent,
            } => {
                let j = format!("j{depth}");
                let (joins, condition, join) = match parent.as_ref() {
                    Self::All {
                        filter: Some(filter),
                    } => (
                        String::new(),
                        None,
                        format!(
                            "(SELECT * FROM {} WHERE ({filter}))",
                            join.quoted()
                        ),
                    ),
                    parent => {
                        let (joins, condition) = parent.joins_and_condition(&j, range, depth + 1);
                        (joins, condition, join.quoted())
                    }
                };
                let joins = format!(
                    " JOIN {join} AS {j} ON {alias}.{} = {j}.{}{joins}",
                    quote_ident(left),
                    quote_ident(right)
                );
                (joins, condition)
            }
        }
    }
}

/// `COPY` format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyFormat {
    /// Faster; possible because the column types match on both databases.
    Binary,
    Text,
}

impl CopyFormat {
    fn sql(self) -> &'static str {
        match self {
            Self::Binary => "binary",
            Self::Text => "text",
        }
    }
}

/// Everything needed to copy one table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub table: TableName,
    pub subset: Subset,
    /// Columns copied: all the columns of the table.
    pub columns: Vec<String>,
    /// Columns used to skip rows that already exist on the destination.
    pub key: Vec<String>,
    pub format: CopyFormat,
    /// How to create the table, if it doesn't exist on the destination.
    pub create: Option<TableDdl>,
}

impl Plan {
    /// Comma-separated quoted columns, each prefixed with `prefix.` if given.
    fn column_list(&self, prefix: Option<&str>) -> String {
        self.columns
            .iter()
            .map(|c| match prefix {
                Some(prefix) => format!("{prefix}.{}", quote_ident(c)),
                None => quote_ident(c),
            })
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// Query that selects the subset on the source, for the catalogids in `range`.
    pub fn select_sql(&self, range: &CatalogidRange) -> String {
        let (joins, condition) = self.subset.joins_and_condition("s", range, 1);
        let mut sql = format!(
            "SELECT {} FROM {} AS s{joins}",
            self.column_list(Some("s")),
            self.table.quoted(),
        );
        if let Some(condition) = condition {
            sql.push_str(&format!(" WHERE {condition}"));
        }
        sql
    }

    /// `COPY` that streams the subset for `range` out of the source.
    pub fn copy_out_sql(&self, range: &CatalogidRange) -> String {
        format!(
            "COPY ({}) TO STDOUT (FORMAT {})",
            self.select_sql(range),
            self.format.sql()
        )
    }

    /// Creates the temporary table on the destination, with the copied columns but no
    /// constraints. Dropped at the end of the transaction.
    pub fn create_staging_sql(&self) -> String {
        format!(
            "CREATE TEMPORARY TABLE {STAGING} ON COMMIT DROP AS SELECT {} FROM {} WITH NO DATA",
            self.column_list(None),
            self.table.quoted()
        )
    }

    /// `COPY` that receives the subset into the temporary table.
    pub fn copy_in_sql(&self) -> String {
        format!(
            "COPY {STAGING} FROM STDIN (FORMAT {})",
            self.format.sql()
        )
    }

    /// Updates the planner statistics of the temporary table, which autovacuum doesn't
    /// see, so the insert uses a good plan (usually a hash anti-join).
    pub fn analyze_staging_sql(&self) -> String {
        format!("ANALYZE {STAGING}")
    }

    /// Settings for the insert of `rows` rows from the temporary table, run in its
    /// transaction, or `None` if the defaults are used.
    ///
    /// Above [`NESTLOOP_THRESHOLD`] rows nested loops are disabled, so that the existing
    /// rows are found with a hash anti-join rather than one index lookup per row, which
    /// for many rows is a random read of the final table each. For fewer rows, the index
    /// lookups are faster than reading the final table (or its rows in the range) whole,
    /// as a hash join must do, so the planner chooses.
    pub fn insert_settings_sql(rows: u64) -> Option<&'static str> {
        (rows > NESTLOOP_THRESHOLD).then_some("SET LOCAL enable_nestloop = off")
    }

    /// Inserts the rows of the temporary table that are not in the final table, by
    /// key. `ON CONFLICT DO NOTHING` also skips rows duplicated in the temporary table
    /// and rows inserted concurrently, if the final table has a unique constraint on
    /// them.
    ///
    /// The statement returns two counts: the rows that are not in the final table by
    /// key, and the rows inserted. The difference is the rows skipped by `ON CONFLICT`,
    /// for example because their primary key is already used by a row of the final
    /// table with a different key, which happens when the key doesn't identify the rows
    /// in the same way on both databases.
    ///
    /// In join mode, a row can be in the temporary table several times (once for each
    /// row of the join tables it matches), so only one row for each key is inserted
    /// (`DISTINCT ON`), whatever the constraints of the final table.
    ///
    /// In catalogid mode, if `catalogid` is part of the key, the rows of the chunk are
    /// all in `range`, so only the rows of the final table in `range` can match them.
    /// The range is then added to the lookup, so that it reads only those rows through
    /// an index on `catalogid` instead of the whole final table, which grows with each
    /// chunk.
    pub fn insert_sql(&self, range: &CatalogidRange) -> String {
        let mut key_match = self
            .key
            .iter()
            .map(|k| {
                let k = quote_ident(k);
                format!("f.{k} = s.{k}")
            })
            .collect::<Vec<_>>()
            .join(" AND ");
        if matches!(self.subset, Subset::Catalogid { .. })
            && self.key.iter().any(|k| k == "catalogid")
            && let Some(in_range) = range.condition("f.catalogid")
        {
            key_match.push_str(&format!(" AND {in_range}"));
        }
        let distinct = if matches!(self.subset, Subset::Join { .. }) && !self.key.is_empty() {
            let key = self
                .key
                .iter()
                .map(|k| format!("s.{}", quote_ident(k)))
                .collect::<Vec<_>>()
                .join(", ");
            format!("DISTINCT ON ({key}) ")
        } else {
            String::new()
        };
        format!(
            "WITH new AS (SELECT {distinct}{s_columns} FROM {STAGING} AS s \
             WHERE NOT EXISTS (SELECT 1 FROM {table} AS f WHERE {key_match})), \
             inserted AS (INSERT INTO {table} ({columns}) SELECT * FROM new \
             ON CONFLICT DO NOTHING RETURNING 1) \
             SELECT (SELECT count(*) FROM new), (SELECT count(*) FROM inserted)",
            table = self.table.quoted(),
            columns = self.column_list(None),
            s_columns = self.column_list(Some("s")),
        )
    }

    /// Vacuums, freezes and analyses the table after the copy.
    pub fn vacuum_sql(&self) -> String {
        format!("VACUUM (FREEZE, ANALYZE) {}", self.table.quoted())
    }
}

/// Options for [`check`].
#[derive(Debug, Clone, Copy)]
pub struct CheckOptions {
    /// Create the tables that don't exist on the destination.
    pub create_tables: bool,
    /// Always use text `COPY`.
    pub text: bool,
}

/// Checks the configuration against both databases and plans the copy of each table.
///
/// For each table, checks that it exists on both databases (or, with `create_tables`,
/// that it can be created) with the same column names and types, that the columns of
/// its subset exist, that the user owns it on the destination (needed to change
/// autovacuum and to vacuum it), and that the key used to skip existing rows can be
/// found. Then runs every statement of the copy without changing anything: the select on
/// the source with `EXPLAIN`, and on the destination, in a transaction that is rolled
/// back, the creation of the table, the temporary table and the insert with `EXPLAIN`.
///
/// All the problems found are reported together.
pub fn check(
    source: &mut Client,
    destination: &mut Client,
    config: &Config,
    options: CheckOptions,
) -> anyhow::Result<Vec<Plan>> {
    let tables: Vec<TableName> = config.tables.iter().map(|t| t.table.clone()).collect();
    let mut source_tables = tables.clone();
    for table in &config.tables {
        if let Mode::Catalogid { target } = &table.mode {
            source_tables.push(target.clone());
        }
    }
    let mut checker = Checker {
        source_columns: table_columns(source, &source_tables)
            .context("failed to read the table definitions on the source")?,
        destination_columns: table_columns(destination, &tables)
            .context("failed to read the table definitions on the destination")?,
        destination_relations: relations(destination, &tables)
            .context("failed to read the tables on the destination")?,
        source,
        destination,
        options,
        plans: BTreeMap::new(),
    };

    let mut plans = Vec::new();
    let mut errors = Vec::new();
    for table in &config.tables {
        match checker.plan(table) {
            Ok(plan) => {
                checker.plans.insert(plan.table.clone(), plan.clone());
                plans.push(plan);
            }
            Err(table_errors) => errors.extend(
                table_errors
                    .into_iter()
                    .map(|err| format!("{}: {err}", table.table)),
            ),
        }
    }
    if !errors.is_empty() {
        anyhow::bail!(
            "the configuration can't be used:\n  {}",
            errors.join("\n  ")
        );
    }
    Ok(plans)
}

struct Checker<'a> {
    source: &'a mut Client,
    destination: &'a mut Client,
    options: CheckOptions,
    source_columns: BTreeMap<TableName, Vec<Column>>,
    destination_columns: BTreeMap<TableName, Vec<Column>>,
    destination_relations: BTreeMap<TableName, Relation>,
    /// Tables already checked, for the tables that join with them.
    plans: BTreeMap<TableName, Plan>,
}

impl Checker<'_> {
    /// Checks a table and plans its copy, or returns the problems found.
    fn plan(&mut self, config: &TableConfig) -> Result<Plan, Vec<String>> {
        let table = &config.table;
        let Some(columns) = self.source_columns.get(table).cloned() else {
            return Err(vec!["does not exist on the source".into()]);
        };
        let has_column = |columns: &[Column], name: &str| columns.iter().any(|c| c.name == name);
        let mut errors = Vec::new();

        // The table on the destination.
        let create = match self.destination_columns.get(table) {
            Some(destination_columns) => {
                errors.extend(self.check_destination(table, &columns, destination_columns));
                None
            }
            None if self.options.create_tables => match TableDdl::from_source(self.source, table) {
                Ok(ddl) => Some(ddl),
                Err(err) => {
                    return Err(vec![format!(
                        "failed to read its definition: {err}"
                    )]);
                }
            },
            None => {
                return Err(vec![
                    "does not exist on the destination; create it or use --create-tables".into(),
                ]);
            }
        };

        // The subset.
        let subset = match &config.mode {
            Mode::All { filter } => Subset::All {
                filter: filter.clone(),
            },
            Mode::Catalogid { target } => {
                if !has_column(&columns, "catalogid") {
                    errors.push("has no catalogid column, needed in catalogid mode".into());
                }
                match self.source_columns.get(target) {
                    None => errors.push(format!(
                        "target table {target} does not exist on the source"
                    )),
                    Some(target_columns) if !has_column(target_columns, "catalogid") => {
                        errors.push(format!(
                            "target table {target} has no catalogid column"
                        ));
                    }
                    Some(_) => {}
                }
                Subset::Catalogid {
                    target: target.clone(),
                }
            }
            Mode::Join { join, left, right } => {
                let Some(parent) = self.plans.get(join) else {
                    errors.push(format!("joins with {join}, which has errors"));
                    return Err(errors);
                };
                let parent_subset = parent.subset.clone();
                let join_columns = parent.columns.clone();
                let (left, right) = match self.join_columns(table, join, left, right) {
                    Ok(columns) => columns,
                    Err(err) => {
                        errors.push(err);
                        return Err(errors);
                    }
                };
                if !has_column(&columns, &left) {
                    errors.push(format!("has no {left} column (left)"));
                }
                if !join_columns.iter().any(|c| c == &right) {
                    errors.push(format!(
                        "join table {join} has no {right} column (right)"
                    ));
                }
                Subset::Join {
                    join: join.clone(),
                    left,
                    right,
                    parent: Box::new(parent_subset),
                }
            }
        };

        // The key used to skip existing rows.
        let key = match &config.key {
            Some(key) => Some(key.clone()),
            None => match self.default_key(table, &columns, create.is_some()) {
                Ok(key) => key,
                Err(err) => {
                    errors.push(format!("{err:#}"));
                    None
                }
            },
        };
        match &key {
            None => errors.push(
                "has no primary key on either database, so existing rows can't be skipped; \
                 give the columns to use as key"
                    .into(),
            ),
            Some(key) => {
                for column in key.iter().filter(|k| !has_column(&columns, k)) {
                    errors.push(format!("has no {column} column (key)"));
                }
            }
        }

        if !errors.is_empty() {
            return Err(errors);
        }
        let plan = Plan {
            table: table.clone(),
            subset,
            columns: columns.into_iter().map(|c| c.name).collect(),
            key: key.unwrap_or_default(),
            format: if self.options.text {
                CopyFormat::Text
            } else {
                CopyFormat::Binary
            },
            create,
        };
        self.dry_run(&plan)
            .map_err(|err| vec![format!("{err:#}")])?;
        Ok(plan)
    }

    /// Checks that an existing table on the destination matches the source and can be
    /// written to.
    fn check_destination(
        &self,
        table: &TableName,
        source: &[Column],
        destination: &[Column],
    ) -> Vec<String> {
        let mut errors = Vec::new();
        // Column order may differ; the column list is given explicitly.
        let diff = ColumnDiff::compare(source, destination);
        if !diff.missing_on_target.is_empty() {
            errors.push(format!(
                "columns missing on the destination: {}",
                diff.missing_on_target.join(", ")
            ));
        }
        if !diff.extra_on_target.is_empty() {
            errors.push(format!(
                "columns on the destination but not on the source: {}",
                diff.extra_on_target.join(", ")
            ));
        }
        for (name, source, destination) in &diff.type_mismatches {
            errors.push(format!(
                "column {name} is {source} on the source but {destination} on the destination"
            ));
        }
        if let Some(relation) = self.destination_relations.get(table) {
            if relation.kind != "r" {
                errors.push(format!(
                    "is a {} on the destination; only ordinary tables are supported",
                    relation.kind_name()
                ));
            }
            if !relation.is_owner {
                errors.push(
                    "the destination user doesn't own the table, which is needed to change \
                     its autovacuum setting and to vacuum it"
                        .into(),
                );
            }
        }
        errors
    }

    /// Resolves the columns of a join. Missing columns default to the other one, or if
    /// both are missing and `join` is the `catalog_to_<table>` table, to the primary key
    /// of the table.
    fn join_columns(
        &mut self,
        table: &TableName,
        join: &TableName,
        left: &Option<String>,
        right: &Option<String>,
    ) -> Result<(String, String), String> {
        match (left, right) {
            (Some(left), Some(right)) => Ok((left.clone(), right.clone())),
            (Some(column), None) | (None, Some(column)) => Ok((column.clone(), column.clone())),
            (None, None) if join.name == format!("catalog_to_{}", table.name) => {
                let key = primary_key(self.source, table)
                    .map_err(|err| format!("failed to read the primary key: {err}"))?;
                match key.as_deref() {
                    Some([key]) => Ok((key.clone(), key.clone())),
                    Some(key) => Err(format!(
                        "the primary key has {} columns; give the left and right columns",
                        key.len()
                    )),
                    None => Err(
                        "has no primary key on the source; give the left and right \
                                 columns"
                            .into(),
                    ),
                }
            }
            (None, None) => Err(format!(
                "give the left and right columns to join with {join} (they default to the \
                 primary key only when joining with catalog_to_{})",
                table.name
            )),
        }
    }

    /// Columns used to skip existing rows when the configuration gives none: the primary
    /// key on the destination, else on the source, else [`catalog_to_key`].
    fn default_key(
        &mut self,
        table: &TableName,
        columns: &[Column],
        creating: bool,
    ) -> anyhow::Result<Option<Vec<String>>> {
        if !creating && let Some(key) = primary_key(self.destination, table)? {
            return Ok(Some(key));
        }
        if let Some(key) = primary_key(self.source, table)? {
            return Ok(Some(key));
        }
        catalog_to_key(self.source, table, columns)
    }

    /// Runs the statements of the copy without changing anything (see [`check`]).
    fn dry_run(&mut self, plan: &Plan) -> anyhow::Result<()> {
        let sql = format!(
            "EXPLAIN {}",
            plan.select_sql(&CatalogidRange::ALL)
        );
        log::debug!("source: {sql}");
        self.source
            .batch_execute(&sql)
            .context("the select on the source fails")?;

        let mut tx = self.destination.transaction()?;
        if let Some(ddl) = &plan.create {
            for sql in ddl
                .before_copy()
                .chain(ddl.indexes.iter().map(String::as_str))
            {
                log::debug!("destination (rolled back): {sql}");
                tx.batch_execute(sql).with_context(|| {
                    format!("the table can't be created on the destination: {sql}")
                })?;
            }
        }
        for (sql, what) in [
            (
                plan.create_staging_sql(),
                "the temporary table can't be created",
            ),
            (
                format!(
                    "EXPLAIN {}",
                    plan.insert_sql(&CatalogidRange::ALL)
                ),
                "the insert fails",
            ),
        ] {
            log::debug!("destination (rolled back): {sql}");
            tx.batch_execute(&sql)
                .with_context(|| format!("{what} on the destination"))?;
        }
        tx.rollback()?;
        Ok(())
    }
}

/// Key used to skip existing rows of a `catalog_to_<name>` table without a primary key:
/// `catalogid` and the column named like the primary key of `<name>` (e.g. `catalogid,
/// source_id` for `catalog_to_gaia_dr3_source`). `None` for other tables, or if `<name>`
/// has no single-column primary key that is also a column of the table.
fn catalog_to_key(
    source: &mut Client,
    table: &TableName,
    columns: &[Column],
) -> anyhow::Result<Option<Vec<String>>> {
    let Some(matched_table) = table.name.strip_prefix("catalog_to_") else {
        return Ok(None);
    };
    let matched_table = TableName::new(&table.schema, matched_table);
    let key = match primary_key(source, &matched_table)?.as_deref() {
        Some([key]) if columns.iter().any(|c| &c.name == key) => key.clone(),
        _ => return Ok(None),
    };
    if !columns.iter().any(|c| c.name == "catalogid") {
        return Ok(None);
    }
    log::debug!("{table} has no primary key; using (catalogid, {key}) to skip existing rows.");
    Ok(Some(vec!["catalogid".to_owned(), key]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target() -> Subset {
        Subset::Catalogid {
            target: TableName::new("targetdb", "target"),
        }
    }

    fn catalog_to() -> Subset {
        Subset::Join {
            join: TableName::new("catalogdb", "catalog_to_gaia_dr3_source"),
            left: "source_id".into(),
            right: "source_id".into(),
            parent: Box::new(target()),
        }
    }

    fn plan(subset: Subset) -> Plan {
        Plan {
            table: TableName::new("catalogdb", "gaia_dr3_source"),
            subset,
            columns: vec!["source_id".into(), "ra".into()],
            key: vec!["source_id".into()],
            format: CopyFormat::Binary,
            create: None,
        }
    }

    #[test]
    fn select_by_catalogid() {
        let plan = plan(target());
        assert_eq!(
            plan.select_sql(&CatalogidRange::ALL),
            "SELECT s.\"source_id\", s.\"ra\" FROM \"catalogdb\".\"gaia_dr3_source\" AS s \
             WHERE s.catalogid IN (SELECT t.catalogid FROM \"targetdb\".\"target\" AS t)"
        );
        let range = CatalogidRange {
            start: Some(10),
            end: None,
        };
        assert_eq!(
            plan.select_sql(&range),
            "SELECT s.\"source_id\", s.\"ra\" FROM \"catalogdb\".\"gaia_dr3_source\" AS s \
             WHERE s.catalogid IN (SELECT t.catalogid FROM \"targetdb\".\"target\" AS t \
             WHERE t.catalogid >= 10) AND s.catalogid >= 10"
        );
    }

    #[test]
    fn select_by_join() {
        let plan = plan(catalog_to());
        assert_eq!(
            plan.subset.target(),
            Some(&TableName::new("targetdb", "target"))
        );
        assert_eq!(
            plan.select_sql(&CatalogidRange::ALL),
            "SELECT s.\"source_id\", s.\"ra\" FROM \"catalogdb\".\"gaia_dr3_source\" AS s \
             JOIN \"catalogdb\".\"catalog_to_gaia_dr3_source\" AS j1 \
             ON s.\"source_id\" = j1.\"source_id\" WHERE j1.catalogid IN \
             (SELECT t.catalogid FROM \"targetdb\".\"target\" AS t)"
        );
        let range = CatalogidRange {
            start: Some(10),
            end: Some(20),
        };
        assert_eq!(
            plan.select_sql(&range),
            "SELECT s.\"source_id\", s.\"ra\" FROM \"catalogdb\".\"gaia_dr3_source\" AS s \
             JOIN \"catalogdb\".\"catalog_to_gaia_dr3_source\" AS j1 \
             ON s.\"source_id\" = j1.\"source_id\" WHERE j1.catalogid IN \
             (SELECT t.catalogid FROM \"targetdb\".\"target\" AS t \
             WHERE t.catalogid >= 10 AND t.catalogid < 20) \
             AND j1.catalogid >= 10 AND j1.catalogid < 20"
        );
        assert!(
            plan.copy_out_sql(&range)
                .ends_with(") TO STDOUT (FORMAT binary)")
        );
    }

    #[test]
    fn select_by_nested_join() {
        let mut plan = plan(Subset::Join {
            join: TableName::new("catalogdb", "gaia_dr3_source"),
            left: "id".into(),
            right: "source_id".into(),
            parent: Box::new(catalog_to()),
        });
        plan.table = TableName::new("catalogdb", "xp");
        assert_eq!(
            plan.select_sql(&CatalogidRange::ALL),
            "SELECT s.\"source_id\", s.\"ra\" FROM \"catalogdb\".\"xp\" AS s \
             JOIN \"catalogdb\".\"gaia_dr3_source\" AS j1 ON s.\"id\" = j1.\"source_id\" \
             JOIN \"catalogdb\".\"catalog_to_gaia_dr3_source\" AS j2 \
             ON j1.\"source_id\" = j2.\"source_id\" WHERE j2.catalogid IN \
             (SELECT t.catalogid FROM \"targetdb\".\"target\" AS t)"
        );
    }

    #[test]
    fn select_all() {
        let all = plan(Subset::All { filter: None });
        assert_eq!(all.subset.target(), None);
        assert_eq!(
            all.select_sql(&CatalogidRange::ALL),
            "SELECT s.\"source_id\", s.\"ra\" FROM \"catalogdb\".\"gaia_dr3_source\" AS s"
        );

        // A table joined with a table copied whole.
        let mut joined = plan(Subset::Join {
            join: TableName::new("catalogdb", "version"),
            left: "version_id".into(),
            right: "id".into(),
            parent: Box::new(Subset::All { filter: None }),
        });
        joined.table = TableName::new("catalogdb", "xp");
        assert_eq!(joined.subset.target(), None);
        assert_eq!(
            joined.select_sql(&CatalogidRange::ALL),
            "SELECT s.\"source_id\", s.\"ra\" FROM \"catalogdb\".\"xp\" AS s \
             JOIN \"catalogdb\".\"version\" AS j1 ON s.\"version_id\" = j1.\"id\""
        );
    }

    #[test]
    fn select_all_with_filter() {
        let filter = || Subset::All {
            filter: Some("source_id > 10 OR ra IS NULL".into()),
        };
        let all = plan(filter());
        assert_eq!(all.subset.target(), None);
        assert_eq!(
            all.select_sql(&CatalogidRange::ALL),
            "SELECT s.\"source_id\", s.\"ra\" FROM \"catalogdb\".\"gaia_dr3_source\" AS s \
             WHERE (source_id > 10 OR ra IS NULL)"
        );

        // A table joined with a filtered table gets its subset, through a subquery so
        // that the unqualified columns of the filter refer to the join table.
        let mut joined = plan(Subset::Join {
            join: TableName::new("catalogdb", "version"),
            left: "version_id".into(),
            right: "id".into(),
            parent: Box::new(filter()),
        });
        joined.table = TableName::new("catalogdb", "xp");
        assert_eq!(joined.subset.target(), None);
        assert_eq!(
            joined.select_sql(&CatalogidRange::ALL),
            "SELECT s.\"source_id\", s.\"ra\" FROM \"catalogdb\".\"xp\" AS s \
             JOIN (SELECT * FROM \"catalogdb\".\"version\" WHERE (source_id > 10 OR ra IS NULL)) \
             AS j1 ON s.\"version_id\" = j1.\"id\""
        );
    }

    #[test]
    fn insert_settings() {
        assert_eq!(Plan::insert_settings_sql(0), None);
        assert_eq!(
            Plan::insert_settings_sql(NESTLOOP_THRESHOLD),
            None
        );
        assert_eq!(
            Plan::insert_settings_sql(NESTLOOP_THRESHOLD + 1),
            Some("SET LOCAL enable_nestloop = off")
        );
    }

    #[test]
    fn insert_skips_existing_rows() {
        let mut plan = plan(target());
        plan.key = vec!["catalogid".into(), "version_id".into()];
        assert_eq!(
            plan.insert_sql(&CatalogidRange::ALL),
            "WITH new AS (SELECT s.\"source_id\", s.\"ra\" FROM sdss_db_subset_staging AS s \
             WHERE NOT EXISTS (SELECT 1 FROM \"catalogdb\".\"gaia_dr3_source\" AS f \
             WHERE f.\"catalogid\" = s.\"catalogid\" AND f.\"version_id\" = s.\"version_id\")), \
             inserted AS (INSERT INTO \"catalogdb\".\"gaia_dr3_source\" (\"source_id\", \"ra\") \
             SELECT * FROM new ON CONFLICT DO NOTHING RETURNING 1) \
             SELECT (SELECT count(*) FROM new), (SELECT count(*) FROM inserted)"
        );
    }

    #[test]
    fn insert_removes_duplicates_in_join_mode() {
        let mut plan = plan(catalog_to());
        plan.key = vec!["source_id".into()];
        assert_eq!(
            plan.insert_sql(&CatalogidRange::ALL),
            "WITH new AS (SELECT DISTINCT ON (s.\"source_id\") s.\"source_id\", s.\"ra\" \
             FROM sdss_db_subset_staging AS s \
             WHERE NOT EXISTS (SELECT 1 FROM \"catalogdb\".\"gaia_dr3_source\" AS f \
             WHERE f.\"source_id\" = s.\"source_id\")), \
             inserted AS (INSERT INTO \"catalogdb\".\"gaia_dr3_source\" (\"source_id\", \"ra\") \
             SELECT * FROM new ON CONFLICT DO NOTHING RETURNING 1) \
             SELECT (SELECT count(*) FROM new), (SELECT count(*) FROM inserted)"
        );
    }

    #[test]
    fn insert_limits_the_lookup_to_the_range() {
        let range = CatalogidRange {
            start: Some(10),
            end: Some(20),
        };
        let mut plan = plan(target());
        plan.key = vec!["catalogid".into()];
        assert_eq!(
            plan.insert_sql(&range),
            "WITH new AS (SELECT s.\"source_id\", s.\"ra\" FROM sdss_db_subset_staging AS s \
             WHERE NOT EXISTS (SELECT 1 FROM \"catalogdb\".\"gaia_dr3_source\" AS f \
             WHERE f.\"catalogid\" = s.\"catalogid\" \
             AND f.catalogid >= 10 AND f.catalogid < 20)), \
             inserted AS (INSERT INTO \"catalogdb\".\"gaia_dr3_source\" (\"source_id\", \"ra\") \
             SELECT * FROM new ON CONFLICT DO NOTHING RETURNING 1) \
             SELECT (SELECT count(*) FROM new), (SELECT count(*) FROM inserted)"
        );
        // An open-ended range.
        let open = CatalogidRange {
            start: Some(10),
            end: None,
        };
        assert!(
            plan.insert_sql(&open)
                .contains("WHERE f.\"catalogid\" = s.\"catalogid\" AND f.catalogid >= 10))")
        );

        // Without catalogid in the key, rows outside the range could match.
        plan.key = vec!["source_id".into()];
        assert!(!plan.insert_sql(&range).contains("f.catalogid >="));

        // In join mode, the rows of the chunk can have catalogids outside the range.
        let mut joined = plan.clone();
        joined.subset = catalog_to();
        joined.key = vec!["catalogid".into(), "source_id".into()];
        assert!(!joined.insert_sql(&range).contains("f.catalogid >="));
    }
}
