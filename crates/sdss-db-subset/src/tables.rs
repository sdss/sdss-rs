//! Tables to copy and how they are specified on the command line.

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use sdss_db::TableName;

/// Schema used for table names given without one.
pub const DEFAULT_SCHEMA: &str = "catalogdb";

/// Tables copied when no `--table` is given, in order: the contents of
/// `default_tables.txt`, embedded at compile time. One table per line, with the same
/// syntax as `--table` (see [`TableSpec`]); blank lines and `#` comments are ignored.
///
/// Order matters if the tables on pipelines have foreign keys: list `catalog` before the
/// `catalog_to_*` tables, and each `catalog_to_<name>` table before `<name>` (the subset
/// of `<name>` is selected on operations, so this is only needed for foreign keys).
pub const DEFAULT_TABLES: &str = include_str!("default_tables.txt");

/// Links of tables to a `catalog_to_*` table, used for tables given without one: the
/// contents of `table_links.txt`, embedded at compile time. Same syntax as
/// [`DEFAULT_TABLES`], but each line must give the `catalog_to_*` table.
pub const TABLE_LINKS: &str = include_str!("table_links.txt");

/// Columns used to skip existing rows, for tables whose primary key can't be used: the
/// contents of `table_keys.txt`, embedded at compile time. One `[schema.]table:column[,column...]`
/// per line; blank lines and `#` comments are ignored.
pub const TABLE_KEYS: &str = include_str!("table_keys.txt");

/// The table keys, parsed from [`TABLE_KEYS`].
pub fn table_keys() -> Result<BTreeMap<TableName, Vec<String>>, String> {
    parse_keys(TABLE_KEYS)
}

/// A table to copy: `[schema.]table[:[schema.]catalog_to_table[:column]]`.
///
/// Tables with a `catalogid` column (`catalog`, `catalog_to_*`) are subset directly by
/// `catalogid`. Other tables are subset through a `catalog_to_*` table: rows whose
/// `column` (by default, the primary key) is matched by a `catalog_to_*` row with a
/// `catalogid` in the target table. That table defaults to `catalog_to_<table>` in the
/// same schema.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableSpec {
    pub table: TableName,
    /// Explicit `catalog_to_*` table, if given.
    pub catalog_to: Option<TableName>,
    /// Explicit column matched with the `catalog_to_*` table, if given.
    pub column: Option<String>,
}

impl TableSpec {
    /// The `catalog_to_*` table used for tables without a `catalogid` column.
    pub fn catalog_to(&self) -> TableName {
        self.catalog_to.clone().unwrap_or_else(|| {
            TableName::new(
                &self.table.schema,
                format!("catalog_to_{}", self.table.name),
            )
        })
    }

    /// The default tables, parsed from [`DEFAULT_TABLES`].
    pub fn defaults() -> Result<Vec<Self>, String> {
        parse_list(DEFAULT_TABLES)
    }

    /// The table links, parsed from [`TABLE_LINKS`].
    pub fn links() -> Result<Vec<Self>, String> {
        let links = parse_list(TABLE_LINKS)?;
        if let Some(link) = links.iter().find(|link| link.catalog_to.is_none()) {
            return Err(format!("{} has no catalog_to table", link.table));
        }
        Ok(links)
    }

    /// Returns the link for this table from `links` if the spec doesn't give its own
    /// `catalog_to_*` table, or the spec itself otherwise.
    pub fn with_link(self, links: &[Self]) -> Self {
        if self.catalog_to.is_some() || self.column.is_some() {
            return self;
        }
        links
            .iter()
            .find(|link| link.table == self.table)
            .cloned()
            .unwrap_or(self)
    }
}

impl FromStr for TableSpec {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let mut parts = s.split(':');
        let table = parse_table_name(parts.next().unwrap_or_default())?;
        let catalog_to = parts.next().map(parse_table_name).transpose()?;
        let column = parts
            .next()
            .map(|column| match column.trim() {
                "" => Err(format!("empty column name in {s:?}")),
                column => Ok(column.to_owned()),
            })
            .transpose()?;
        if parts.next().is_some() {
            return Err(format!(
                "invalid table {s:?}; expected [schema.]table[:[schema.]catalog_to_table[:column]]"
            ));
        }
        Ok(Self {
            table,
            catalog_to,
            column,
        })
    }
}

impl fmt::Display for TableSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.table)
    }
}

/// Non-empty lines of a list with `#` comments removed, with their line numbers.
fn entries(list: &str) -> impl Iterator<Item = (usize, &str)> {
    list.lines().enumerate().filter_map(|(i, line)| {
        let entry = line.split_once('#').map_or(line, |(entry, _)| entry).trim();
        (!entry.is_empty()).then_some((i + 1, entry))
    })
}

/// Parses a list of table specs, one per line, ignoring blank lines and `#` comments.
pub fn parse_list(list: &str) -> Result<Vec<TableSpec>, String> {
    entries(list)
        .map(|(n, spec)| spec.parse().map_err(|err| format!("line {n}: {err}")))
        .collect()
}

/// Parses a list of table keys, `[schema.]table:column[,column...]` per line, ignoring
/// blank lines and `#` comments.
pub fn parse_keys(list: &str) -> Result<BTreeMap<TableName, Vec<String>>, String> {
    let mut keys = BTreeMap::new();
    for (n, entry) in entries(list) {
        let (table, columns) = entry
            .split_once(':')
            .ok_or_else(|| format!("line {n}: expected [schema.]table:column[,column...]"))?;
        let table = parse_table_name(table).map_err(|err| format!("line {n}: {err}"))?;
        let columns: Vec<String> = columns.split(',').map(|c| c.trim().to_owned()).collect();
        if columns.iter().any(String::is_empty) {
            return Err(format!("line {n}: empty column name"));
        }
        if keys.insert(table.clone(), columns).is_some() {
            return Err(format!(
                "line {n}: {table} is listed more than once"
            ));
        }
    }
    Ok(keys)
}

/// Parses `schema.table` or `table` (in [`DEFAULT_SCHEMA`]).
pub fn parse_table_name(s: &str) -> Result<TableName, String> {
    let s = s.trim();
    let (schema, name) = s.split_once('.').unwrap_or((DEFAULT_SCHEMA, s));
    if schema.is_empty() || name.is_empty() || name.contains('.') {
        return Err(format!(
            "invalid table name {s:?}; expected [schema.]table"
        ));
    }
    Ok(TableName::new(schema, name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_parse() {
        TableSpec::defaults().unwrap();
    }

    #[test]
    fn links_parse() {
        TableSpec::links().unwrap();
    }

    #[test]
    fn with_link() {
        let links = parse_list("a:c2t:x").unwrap();
        let linked = "a".parse::<TableSpec>().unwrap().with_link(&links);
        assert_eq!(
            linked.catalog_to(),
            TableName::new("catalogdb", "c2t")
        );
        assert_eq!(linked.column.as_deref(), Some("x"));

        let explicit = "a:other".parse::<TableSpec>().unwrap().with_link(&links);
        assert_eq!(
            explicit.catalog_to(),
            TableName::new("catalogdb", "other")
        );

        let unlinked = "b".parse::<TableSpec>().unwrap().with_link(&links);
        assert_eq!(unlinked.catalog_to, None);
    }

    #[test]
    fn keys() {
        table_keys().unwrap();
        let keys = parse_keys("# c\na:x\n b.c : x , y # z\n").unwrap();
        assert_eq!(keys[&TableName::new("catalogdb", "a")], ["x"]);
        assert_eq!(keys[&TableName::new("b", "c")], ["x", "y"]);
        assert!(parse_keys("a").is_err());
        assert!(parse_keys("a:x,").is_err());
        assert!(parse_keys("a:x\na:y").is_err());
    }

    #[test]
    fn list() {
        let specs = parse_list("# header\n\ncatalog\n  x.y:x.c2y  # comment\n").unwrap();
        assert_eq!(specs.len(), 2);
        assert_eq!(
            specs[0].table,
            TableName::new("catalogdb", "catalog")
        );
        assert_eq!(specs[1].catalog_to(), TableName::new("x", "c2y"));
        assert!(parse_list("a.b.c").unwrap_err().starts_with("line 1:"));
    }

    #[test]
    fn parse() {
        let spec: TableSpec = "gaia_dr3_source".parse().unwrap();
        assert_eq!(
            spec.table,
            TableName::new("catalogdb", "gaia_dr3_source")
        );
        assert_eq!(
            spec.catalog_to(),
            TableName::new("catalogdb", "catalog_to_gaia_dr3_source")
        );

        let spec: TableSpec = "other.twomass_psc:catalogdb.catalog_to_twomass_psc"
            .parse()
            .unwrap();
        assert_eq!(spec.table, TableName::new("other", "twomass_psc"));
        assert_eq!(
            spec.catalog_to(),
            TableName::new("catalogdb", "catalog_to_twomass_psc")
        );
        assert_eq!(spec.column, None);

        let spec: TableSpec = "gaia_dr3_allwise_neighbourhood:catalog_to_gaia_dr3_source:source_id"
            .parse()
            .unwrap();
        assert_eq!(
            spec.catalog_to(),
            TableName::new("catalogdb", "catalog_to_gaia_dr3_source")
        );
        assert_eq!(spec.column.as_deref(), Some("source_id"));
    }

    #[test]
    fn invalid() {
        assert!("".parse::<TableSpec>().is_err());
        assert!("a.".parse::<TableSpec>().is_err());
        assert!("a.b.c".parse::<TableSpec>().is_err());
        assert!("a.b:".parse::<TableSpec>().is_err());
        assert!("a:b:".parse::<TableSpec>().is_err());
        assert!("a:b:c:d".parse::<TableSpec>().is_err());
    }
}
