//! How each table is subset and copied: the SQL statements, built from the table
//! definitions on both servers.

use anyhow::{Context, bail};
use sdss_db::catalog::{Column, ColumnDiff, primary_key, table_columns};
use sdss_db::postgres::Client;
use sdss_db::{TableName, quote_ident};

use crate::chunks::CatalogidRange;
use crate::tables::TableSpec;

/// Name of the temporary table on pipelines that receives the subset.
const STAGING: &str = "sdss_db_subset_staging";

/// How the rows to copy are selected on operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Subset {
    /// Rows whose `catalogid` is in the target table.
    Catalogid,
    /// Rows whose `column` is in the column with the same name of a row of
    /// `catalog_to` whose `catalogid` is in the target table.
    CatalogTo {
        catalog_to: TableName,
        /// Given in the spec or, by default, the primary key of the table.
        column: String,
    },
}

/// `COPY` format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyFormat {
    /// Faster, but requires the same column types on both servers.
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
    /// Table on operations whose catalogids define the subset.
    pub target_table: TableName,
    pub subset: Subset,
    /// Columns copied: all the columns of the table on operations.
    pub columns: Vec<String>,
    /// Columns used to skip rows that already exist on pipelines: the primary key.
    pub key: Vec<String>,
    pub format: CopyFormat,
}

impl Plan {
    /// Inspects the table on both servers and decides how to copy it. `key`, if given,
    /// overrides the columns used to skip existing rows.
    pub fn new(
        operations: &mut Client,
        pipelines: &mut Client,
        spec: &TableSpec,
        key: Option<&[String]>,
        target_table: &TableName,
        force_text: bool,
    ) -> anyhow::Result<Self> {
        let table = &spec.table;
        let catalog_to = spec.catalog_to();

        let mut source = table_columns(operations, &[table.clone(), catalog_to.clone()])
            .context("failed to read table definitions on operations")?;
        let source_columns = source
            .remove(table)
            .with_context(|| format!("{table} does not exist on operations"))?;
        let has_column = |columns: &[Column], name: &str| columns.iter().any(|c| c.name == name);

        let subset = if has_column(&source_columns, "catalogid") {
            if spec.catalog_to.is_some() || spec.column.is_some() {
                log::warn!("{table} has a catalogid column; ignoring the catalog_to table.");
            }
            Subset::Catalogid
        } else {
            let catalog_to_columns = source.remove(&catalog_to).with_context(|| {
                format!(
                    "{table} has no catalogid column and {catalog_to} does not exist on \
                     operations; give the catalog_to table as {table}:schema.catalog_to_table"
                )
            })?;
            if !has_column(&catalog_to_columns, "catalogid") {
                bail!("{catalog_to} has no catalogid column");
            }
            let hint = format!("give the column as {table}:{catalog_to}:column");
            let column = match &spec.column {
                Some(column) if has_column(&source_columns, column) => column.clone(),
                Some(column) => bail!("{table} has no {column} column"),
                None => match primary_key(operations, table)?.as_deref() {
                    Some([key]) => key.clone(),
                    Some(key) => bail!(
                        "the primary key of {table} on operations has {} columns; {hint}",
                        key.len()
                    ),
                    None => bail!("{table} has no primary key on operations; {hint}"),
                },
            };
            if !has_column(&catalog_to_columns, &column) {
                bail!("{catalog_to} has no {column} column; {hint}");
            }
            Subset::CatalogTo { catalog_to, column }
        };

        let target_columns = table_columns(pipelines, std::slice::from_ref(table))
            .context("failed to read table definitions on pipelines")?
            .remove(table)
            .with_context(|| format!("{table} does not exist on pipelines; create it first"))?;
        let diff = ColumnDiff::compare(&source_columns, &target_columns);
        // Column order may differ; the column list is given explicitly.
        for (columns, side) in [
            (&diff.missing_on_target, "missing on pipelines"),
            (
                &diff.extra_on_target,
                "on pipelines but not on operations",
            ),
        ] {
            if !columns.is_empty() {
                bail!("columns {side}: {}", columns.join(", "));
            }
        }
        let format = if force_text {
            CopyFormat::Text
        } else if diff.type_mismatches.is_empty() {
            CopyFormat::Binary
        } else {
            for (name, source, target) in &diff.type_mismatches {
                log::warn!("{table}.{name} is {source} on operations but {target} on pipelines.");
            }
            log::warn!("Using text COPY for {table} because of the column type differences.");
            CopyFormat::Text
        };

        let key = match key {
            Some(key) => key.to_vec(),
            None => default_key(operations, pipelines, table, &source_columns)?,
        };
        if let Some(column) = key
            .iter()
            .find(|k| !source_columns.iter().any(|c| &c.name == *k))
        {
            bail!("key column {column} of {table} is not on operations");
        }

        Ok(Self {
            table: table.clone(),
            target_table: target_table.clone(),
            subset,
            columns: source_columns.into_iter().map(|c| c.name).collect(),
            key,
            format,
        })
    }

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

    /// Query that selects the subset on operations, for the catalogids in `range`.
    ///
    /// The range is applied both to the target table and to the `catalogid` column that
    /// is matched with it, so that indexes on the latter can be used.
    pub fn select_sql(&self, range: &CatalogidRange) -> String {
        let in_range = |column: &str| {
            range
                .condition(column)
                .map(|c| format!(" AND {c}"))
                .unwrap_or_default()
        };
        let catalogids = match range.condition("t.catalogid") {
            Some(condition) => format!(
                "SELECT t.catalogid FROM {} AS t WHERE {condition}",
                self.target_table.quoted()
            ),
            None => format!(
                "SELECT t.catalogid FROM {} AS t",
                self.target_table.quoted()
            ),
        };
        let condition = match &self.subset {
            Subset::Catalogid => format!(
                "s.catalogid IN ({catalogids}){}",
                in_range("s.catalogid")
            ),
            Subset::CatalogTo { catalog_to, column } => format!(
                "s.{} IN (SELECT c2t.{} FROM {} AS c2t \
                 WHERE c2t.catalogid IN ({catalogids}){})",
                quote_ident(column),
                quote_ident(column),
                catalog_to.quoted(),
                in_range("c2t.catalogid")
            ),
        };
        format!(
            "SELECT {} FROM {} AS s WHERE {condition}",
            self.column_list(Some("s")),
            self.table.quoted()
        )
    }

    /// `COPY` that streams the subset for `range` out of operations.
    pub fn copy_out_sql(&self, range: &CatalogidRange) -> String {
        format!(
            "COPY ({}) TO STDOUT (FORMAT {})",
            self.select_sql(range),
            self.format.sql()
        )
    }

    /// Creates the temporary table on pipelines, with the copied columns and their types
    /// on pipelines, but no constraints. Dropped at the end of the transaction.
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

    /// Inserts the rows of the temporary table that are not in the final table, by
    /// primary key. `ON CONFLICT DO NOTHING` also skips rows duplicated in the temporary
    /// table and rows inserted concurrently.
    pub fn insert_sql(&self) -> String {
        let key_match = self
            .key
            .iter()
            .map(|k| {
                let k = quote_ident(k);
                format!("f.{k} = s.{k}")
            })
            .collect::<Vec<_>>()
            .join(" AND ");
        format!(
            "INSERT INTO {table} ({columns}) SELECT {s_columns} FROM {STAGING} AS s \
             WHERE NOT EXISTS (SELECT 1 FROM {table} AS f WHERE {key_match}) \
             ON CONFLICT DO NOTHING",
            table = self.table.quoted(),
            columns = self.column_list(None),
            s_columns = self.column_list(Some("s")),
        )
    }
}

/// Columns used to skip existing rows when `table_keys.txt` doesn't list the table: the
/// primary key on pipelines, else on operations, else [`catalog_to_key`].
fn default_key(
    operations: &mut Client,
    pipelines: &mut Client,
    table: &TableName,
    columns: &[Column],
) -> anyhow::Result<Vec<String>> {
    if let Some(key) = primary_key(pipelines, table)? {
        return Ok(key);
    }
    if let Some(key) = primary_key(operations, table)? {
        return Ok(key);
    }
    catalog_to_key(operations, table, columns)?.with_context(|| {
        format!(
            "{table} has no primary key on either server; can't skip existing rows. \
             Add its key to table_keys.txt"
        )
    })
}

/// Key used to skip existing rows of a `catalog_to_<name>` table without a primary key:
/// `catalogid` and the column named like the primary key of `<name>` (e.g. `catalogid,
/// source_id` for `catalog_to_gaia_dr3_source`). `None` for other tables, or if `<name>`
/// has no single-column primary key that is also a column of the table.
fn catalog_to_key(
    operations: &mut Client,
    table: &TableName,
    columns: &[Column],
) -> anyhow::Result<Option<Vec<String>>> {
    let Some(matched_table) = table.name.strip_prefix("catalog_to_") else {
        return Ok(None);
    };
    let matched_table = TableName::new(&table.schema, matched_table);
    let key = match primary_key(operations, &matched_table)?.as_deref() {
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

    fn plan(subset: Subset) -> Plan {
        Plan {
            table: TableName::new("catalogdb", "gaia_dr3_source"),
            target_table: TableName::new("targetdb", "target"),
            subset,
            columns: vec!["source_id".into(), "ra".into()],
            key: vec!["source_id".into()],
            format: CopyFormat::Binary,
        }
    }

    #[test]
    fn select_by_catalogid() {
        let plan = plan(Subset::Catalogid);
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
    fn select_through_catalog_to() {
        let plan = plan(Subset::CatalogTo {
            catalog_to: TableName::new("catalogdb", "catalog_to_gaia_dr3_source"),
            column: "source_id".into(),
        });
        assert_eq!(
            plan.select_sql(&CatalogidRange::ALL),
            "SELECT s.\"source_id\", s.\"ra\" FROM \"catalogdb\".\"gaia_dr3_source\" AS s \
             WHERE s.\"source_id\" IN (SELECT c2t.\"source_id\" FROM \
             \"catalogdb\".\"catalog_to_gaia_dr3_source\" AS c2t WHERE c2t.catalogid IN \
             (SELECT t.catalogid FROM \"targetdb\".\"target\" AS t))"
        );
        let range = CatalogidRange {
            start: Some(10),
            end: Some(20),
        };
        assert_eq!(
            plan.select_sql(&range),
            "SELECT s.\"source_id\", s.\"ra\" FROM \"catalogdb\".\"gaia_dr3_source\" AS s \
             WHERE s.\"source_id\" IN (SELECT c2t.\"source_id\" FROM \
             \"catalogdb\".\"catalog_to_gaia_dr3_source\" AS c2t WHERE c2t.catalogid IN \
             (SELECT t.catalogid FROM \"targetdb\".\"target\" AS t \
             WHERE t.catalogid >= 10 AND t.catalogid < 20) \
             AND c2t.catalogid >= 10 AND c2t.catalogid < 20)"
        );
        assert!(
            plan.copy_out_sql(&range)
                .ends_with(") TO STDOUT (FORMAT binary)")
        );
    }

    #[test]
    fn insert_skips_existing_rows() {
        let mut plan = plan(Subset::Catalogid);
        plan.key = vec!["catalogid".into(), "version_id".into()];
        assert_eq!(
            plan.insert_sql(),
            "INSERT INTO \"catalogdb\".\"gaia_dr3_source\" (\"source_id\", \"ra\") \
             SELECT s.\"source_id\", s.\"ra\" FROM sdss_db_subset_staging AS s \
             WHERE NOT EXISTS (SELECT 1 FROM \"catalogdb\".\"gaia_dr3_source\" AS f \
             WHERE f.\"catalogid\" = s.\"catalogid\" AND f.\"version_id\" = s.\"version_id\") \
             ON CONFLICT DO NOTHING"
        );
    }
}
