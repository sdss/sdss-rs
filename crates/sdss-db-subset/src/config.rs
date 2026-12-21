//! The configuration file: the tables to copy and how each one is subset.
//!
//! ```yaml
//! tables:
//!   - table: catalogdb.catalog
//!     mode: catalogid                    # rows whose catalogid is in targetdb.target
//!   - table: catalogdb.catalog_to_gaia_dr3_source
//!     mode: catalogid
//!     target: targetdb.target            # optional; the default
//!   - table: catalogdb.gaia_dr3_source
//!     mode: join                         # rows that join with the subset of another table
//!     join: catalogdb.catalog_to_gaia_dr3_source
//!     # left/right default to the primary key, because the join table is the
//!     # catalog_to table of this one.
//!   - table: catalogdb.gaia_dr3_xp_params
//!     mode: join
//!     join: catalogdb.gaia_dr3_source
//!     left: source_id                    # column of this table
//!     right: source_id                   # column of the join table
//!     key: [source_id]                   # optional; columns used to skip existing rows
//!                                        # (a list, or a string like "a, b")
//!   - table: catalogdb.version
//!     mode: all                          # all the rows, not a subset
//!   - table: catalogdb.sdss_id_flat
//!     mode: all
//!     where: sdss_id > 1000              # optional; only the rows that match
//! ```

use std::collections::BTreeSet;
use std::io::Read;
use std::path::Path;

use anyhow::{Context, bail};
use sdss_db::TableName;
use serde::Deserialize;

/// Table whose catalogids define the subset of `catalogid` tables, if none is given.
pub const DEFAULT_TARGET_TABLE: &str = "targetdb.target";

/// A validated configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// Tables to copy, in order. A `join` table comes after the table it joins with.
    pub tables: Vec<TableConfig>,
}

/// A table to copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableConfig {
    pub table: TableName,
    pub mode: Mode,
    /// Columns used to skip rows that already exist on the destination. By default,
    /// the primary key.
    pub key: Option<Vec<String>>,
}

/// How the rows of a table are selected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mode {
    /// All the rows, or with `filter` those for which this SQL condition is true.
    All { filter: Option<String> },
    /// Rows whose `catalogid` is in `target`.
    Catalogid { target: TableName },
    /// Rows whose `left` column matches the `right` column of a row in the subset of
    /// `join`, which is defined earlier in the configuration. Columns not given are
    /// resolved against the database (see [`crate::plan`]).
    Join {
        join: TableName,
        left: Option<String>,
        right: Option<String>,
    },
}

/// The file as written, before validation.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConfig {
    tables: Vec<RawTable>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTable {
    table: String,
    mode: RawMode,
    target: Option<String>,
    join: Option<String>,
    left: Option<String>,
    right: Option<String>,
    key: Option<RawKey>,
    r#where: Option<String>,
}

/// The `key` of a table: a list of columns, or a string with the columns separated by
/// commas (e.g. `catalogid, source_id`).
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RawKey {
    List(Vec<String>),
    String(String),
}

impl RawKey {
    /// The columns of the key. A string is split by commas; an empty string has no
    /// columns.
    fn into_columns(self) -> Vec<String> {
        match self {
            Self::List(columns) => columns,
            Self::String(text) if text.trim().is_empty() => Vec::new(),
            Self::String(text) => text.split(',').map(str::to_owned).collect(),
        }
    }
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum RawMode {
    All,
    Catalogid,
    Join,
}

impl Config {
    /// Reads and validates a configuration file, or standard input if `path` is `-`.
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        Self::read(path, std::io::stdin().lock())
    }

    /// Like [`Config::load`], reading `stdin` if `path` is `-`.
    fn read(path: &Path, mut stdin: impl Read) -> anyhow::Result<Self> {
        let name = display_name(path);
        let text = if is_stdin(path) {
            let mut text = String::new();
            stdin
                .read_to_string(&mut text)
                .with_context(|| format!("failed to read {name}"))?;
            text
        } else {
            std::fs::read_to_string(path).with_context(|| format!("failed to read {name}"))?
        };
        Self::parse(&text).with_context(|| format!("invalid configuration in {name}"))
    }

    /// Parses and validates a configuration. Checks everything that doesn't need a
    /// database; all the problems found are reported together.
    pub fn parse(text: &str) -> anyhow::Result<Self> {
        let raw: RawConfig = serde_norway::from_str(text)?;
        if raw.tables.is_empty() {
            bail!("no tables to copy");
        }

        let mut errors = Vec::new();
        let mut tables: Vec<TableConfig> = Vec::new();
        let mut seen = BTreeSet::new();
        for (i, raw) in raw.tables.into_iter().enumerate() {
            let label = format!("tables[{i}] ({})", raw.table.trim());
            match TableConfig::from_raw(raw, &seen) {
                Ok(table) => {
                    if !seen.insert(table.table.clone()) {
                        errors.push(format!("{label}: listed more than once"));
                    }
                    tables.push(table);
                }
                Err(err) => errors.push(format!("{label}: {err}")),
            }
        }
        if !errors.is_empty() {
            bail!("{}", errors.join("\n"));
        }
        Ok(Self { tables })
    }
}

impl TableConfig {
    /// Validates a table. `previous` are the tables defined before it.
    fn from_raw(raw: RawTable, previous: &BTreeSet<TableName>) -> Result<Self, String> {
        let table = parse_table_name(&raw.table)?;
        let key = match raw.key.map(RawKey::into_columns) {
            Some(key) if key.is_empty() => return Err("key is empty".into()),
            Some(key) => Some(
                key.into_iter()
                    .map(|column| non_empty(Some(column)).ok_or("empty column name in key"))
                    .collect::<Result<Vec<_>, _>>()?,
            ),
            None => None,
        };
        let not_allowed =
            |field: &str, mode: &str| format!("{field} is not allowed in {mode} mode");

        let mode = match raw.mode {
            RawMode::All => {
                for (field, value) in [
                    ("target", &raw.target),
                    ("join", &raw.join),
                    ("left", &raw.left),
                    ("right", &raw.right),
                ] {
                    if value.is_some() {
                        return Err(not_allowed(field, "all"));
                    }
                }
                let filter = match raw.r#where {
                    Some(filter) => Some(non_empty(Some(filter)).ok_or("where is empty")?),
                    None => None,
                };
                Mode::All { filter }
            }
            RawMode::Catalogid => {
                for (field, value) in [
                    ("where", &raw.r#where),
                    ("join", &raw.join),
                    ("left", &raw.left),
                    ("right", &raw.right),
                ] {
                    if value.is_some() {
                        return Err(not_allowed(field, "catalogid"));
                    }
                }
                let target = raw.target.as_deref().unwrap_or(DEFAULT_TARGET_TABLE);
                Mode::Catalogid {
                    target: parse_table_name(target).map_err(|err| format!("target: {err}"))?,
                }
            }
            RawMode::Join => {
                for (field, value) in [("target", &raw.target), ("where", &raw.r#where)] {
                    if value.is_some() {
                        return Err(not_allowed(field, "join"));
                    }
                }
                let join = raw
                    .join
                    .ok_or("join mode needs the table to join with, in join")?;
                let join = parse_table_name(&join).map_err(|err| format!("join: {err}"))?;
                if join == table {
                    return Err("a table can't be joined with itself".into());
                }
                if !previous.contains(&join) {
                    return Err(format!(
                        "joins with {join}, which must be defined earlier in the configuration"
                    ));
                }
                Mode::Join {
                    join,
                    left: non_empty(raw.left),
                    right: non_empty(raw.right),
                }
            }
        };
        Ok(Self { table, mode, key })
    }
}

/// Whether the configuration `path` means standard input.
fn is_stdin(path: &Path) -> bool {
    path == Path::new("-")
}

/// How to refer to the configuration `path` in messages.
pub fn display_name(path: &Path) -> String {
    if is_stdin(path) {
        "standard input".to_owned()
    } else {
        path.display().to_string()
    }
}

/// The value trimmed, or `None` if missing or empty.
fn non_empty(value: Option<String>) -> Option<String> {
    value
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

/// Parses `schema.table`. The schema is required.
pub fn parse_table_name(s: &str) -> Result<TableName, String> {
    let s = s.trim();
    match s.split_once('.') {
        Some((schema, name)) if !schema.is_empty() && !name.is_empty() && !name.contains('.') => {
            Ok(TableName::new(schema, name))
        }
        _ => Err(format!(
            "invalid table name {s:?}; expected schema.table"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(s: &str) -> TableName {
        parse_table_name(s).unwrap()
    }

    #[test]
    fn example_parses() {
        let config = Config::parse(include_str!("../config.example.yaml")).unwrap();
        assert_eq!(config.tables[0].table, name("catalogdb.version"));
        assert_eq!(config.tables[0].mode, Mode::All { filter: None });
    }

    #[test]
    fn read_from_stdin() {
        let text = "tables:\n - {table: a.b, mode: all, where: x > 1}";
        let config = Config::read(Path::new("-"), text.as_bytes()).unwrap();
        assert_eq!(config.tables[0].table, name("a.b"));

        let err = Config::read(Path::new("-"), "tables: []".as_bytes()).unwrap_err();
        assert!(format!("{err:#}").contains("invalid configuration in standard input"));
        assert_eq!(display_name(Path::new("-")), "standard input");
        assert_eq!(display_name(Path::new("a.yaml")), "a.yaml");
    }

    #[test]
    fn modes() {
        let config = Config::parse(
            "tables:
               - table: a.c2t
                 mode: catalogid
               - table: a.t
                 mode: catalogid
                 target: b.targets
               - table: a.x
                 mode: join
                 join: a.c2t
               - table: a.y
                 mode: join
                 join: a.x
                 left: ' id '
                 right: ''
                 key: [id, other]
               - table: a.v
                 mode: all
               - table: a.u
                 mode: all
                 where: ' id > 10 '
               - table: a.w
                 mode: join
                 join: a.v
                 left: id
            ",
        )
        .unwrap();
        let modes: Vec<_> = config.tables.iter().map(|t| t.mode.clone()).collect();
        assert_eq!(
            modes,
            [
                Mode::Catalogid {
                    target: name(DEFAULT_TARGET_TABLE)
                },
                Mode::Catalogid {
                    target: name("b.targets")
                },
                Mode::Join {
                    join: name("a.c2t"),
                    left: None,
                    right: None
                },
                Mode::Join {
                    join: name("a.x"),
                    left: Some("id".into()),
                    right: None
                },
                Mode::All { filter: None },
                Mode::All {
                    filter: Some("id > 10".into())
                },
                Mode::Join {
                    join: name("a.v"),
                    left: Some("id".into()),
                    right: None
                },
            ]
        );
        assert_eq!(
            config.tables[3].key.as_deref(),
            Some(&["id".to_owned(), "other".to_owned()][..])
        );
    }

    #[test]
    fn key_as_string() {
        let config = Config::parse(
            "tables:
               - {table: a.b, mode: all, key: 'sdss_id, catalogid'}
               - {table: a.c, mode: all, key: pk}
            ",
        )
        .unwrap();
        assert_eq!(
            config.tables[0].key.as_deref(),
            Some(&["sdss_id".to_owned(), "catalogid".to_owned()][..])
        );
        assert_eq!(
            config.tables[1].key.as_deref(),
            Some(&["pk".to_owned()][..])
        );
    }

    #[test]
    fn errors() {
        let err = |text: &str| Config::parse(text).unwrap_err().to_string();
        assert!(err("tables: []").contains("no tables"));
        assert!(err("tables:\n - {table: a.b, mode: other}").contains("unknown variant"));
        assert!(
            err("tables:\n - {table: a.b, mode: catalogid, typo: 1}").contains("unknown field")
        );
        assert!(err("tables:\n - {table: b, mode: catalogid}").contains("expected schema.table"));
        assert!(
            err("tables:\n - {table: a.b, mode: catalogid, join: a.c}")
                .contains("join is not allowed")
        );
        assert!(
            err("tables:\n - {table: a.b, mode: join, target: a.c}")
                .contains("target is not allowed")
        );
        assert!(
            err("tables:\n - {table: a.b, mode: all, target: a.c}")
                .contains("target is not allowed in all mode")
        );
        assert!(
            err("tables:\n - {table: a.b, mode: catalogid, where: x > 1}")
                .contains("where is not allowed in catalogid mode")
        );
        assert!(
            err("tables:\n - {table: a.b, mode: join, join: a.c, where: x > 1}")
                .contains("where is not allowed in join mode")
        );
        assert!(err("tables:\n - {table: a.b, mode: all, where: ' '}").contains("where is empty"));
        assert!(err("tables:\n - {table: a.b, mode: join}").contains("needs the table"));
        assert!(err("tables:\n - {table: a.b, mode: join, join: a.b}").contains("itself"));
        assert!(err("tables:\n - {table: a.b, mode: catalogid, key: []}").contains("key is empty"));
        assert!(
            err("tables:\n - {table: a.b, mode: catalogid, key: ' '}").contains("key is empty")
        );
        assert!(
            err("tables:\n - {table: a.b, mode: catalogid, key: 'a,,b'}")
                .contains("empty column name in key")
        );

        // Joins must come after the table they join with; all errors are reported.
        let message = err("tables:
             - {table: a.x, mode: join, join: a.c2t}
             - {table: a.c2t, mode: catalogid}
             - {table: a.c2t, mode: catalogid}");
        assert!(
            message.contains("tables[0] (a.x): joins with a.c2t, which must be defined earlier")
        );
        assert!(message.contains("tables[2] (a.c2t): listed more than once"));
    }
}
