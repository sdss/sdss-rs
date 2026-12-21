//! Generating a configuration file from the tables of a source database.
//!
//! The configuration has the `version`, `sdss_id_flat` and `sdss_id_to_catalog` tables of
//! the catalogue schema, if they exist, copied whole; the `catalog` table and every
//! `catalog_to_<name>` table, subset by `catalogid`; and each `<name>` table that exists,
//! joined with its `catalog_to_<name>` table. A `<name>` table is joined by its primary key,
//! matched with the column of the same name in `catalog_to_<name>` or else with
//! `target_id`. Tables that can't be configured automatically are written commented
//! out, with the reason.

use std::collections::BTreeMap;
use std::fmt::Write;

use anyhow::{Context, bail};
use sdss_db::catalog::{primary_key, table_columns};
use sdss_db::postgres::Client;
use sdss_db::{Server, TableName};

use crate::config::Config;

const CATALOG_TO: &str = "catalog_to_";

/// Tables copied whole (`mode: all`), after `version` and before `catalog`, if they exist.
const SDSS_ID_TABLES: [&str; 2] = ["sdss_id_flat", "sdss_id_to_catalog"];

/// Table copied whole (`mode: all`), first, if it exists.
const VERSION_TABLE: &str = "version";

/// Whether a table of the generated configuration is subset by `catalogid`.
fn is_catalogid_table(name: &str) -> bool {
    name == "catalog" || name.starts_with(CATALOG_TO)
}

/// Whether a table of the generated configuration is copied whole.
fn is_all_table(name: &str) -> bool {
    name == VERSION_TABLE || SDSS_ID_TABLES.contains(&name)
}

/// Column of `catalog_to_<name>` tables matched with `<name>` when they have no column
/// named like the primary key of `<name>`.
const TARGET_ID: &str = "target_id";

/// A table of the catalogue schema.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TableInfo {
    pub columns: Vec<String>,
    pub primary_key: Option<Vec<String>>,
}

impl TableInfo {
    fn has_column(&self, name: &str) -> bool {
        self.columns.iter().any(|c| c == name)
    }

    /// The primary key, if it has a single column.
    fn single_key(&self) -> Option<&str> {
        match self.primary_key.as_deref() {
            Some([key]) => Some(key),
            _ => None,
        }
    }
}

/// Reads the ordinary and partitioned tables of `schema` on the source.
pub fn read_schema(
    client: &mut Client,
    schema: &str,
) -> anyhow::Result<BTreeMap<String, TableInfo>> {
    let names: Vec<String> = client
        .query(
            "SELECT c.relname::text FROM pg_class c
             JOIN pg_namespace n ON n.oid = c.relnamespace
             WHERE n.nspname = $1 AND c.relkind IN ('r', 'p') AND NOT c.relispartition",
            &[&schema],
        )
        .context("failed to list the tables")?
        .iter()
        .map(|row| row.get(0))
        .collect();
    // Only the version table, the catalogid tables and the <name> tables of
    // catalog_to_<name> are needed.
    let wanted: Vec<TableName> = names
        .iter()
        .filter(|name| {
            is_all_table(name)
                || is_catalogid_table(name)
                || names.contains(&format!("{CATALOG_TO}{name}"))
        })
        .map(|name| TableName::new(schema, name.as_str()))
        .collect();
    let columns = table_columns(client, &wanted).context("failed to read the columns")?;

    let mut tables = BTreeMap::new();
    for table in wanted {
        let primary_key = primary_key(client, &table)
            .with_context(|| format!("failed to read the primary key of {table}"))?;
        let info = TableInfo {
            columns: columns
                .get(&table)
                .map(|columns| columns.iter().map(|c| c.name.clone()).collect())
                .unwrap_or_default(),
            primary_key,
        };
        tables.insert(table.name, info);
    }
    Ok(tables)
}

/// A table of the generated configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Entry {
    /// A table copied whole.
    All { table: String },
    Catalogid {
        table: String,
        key: Option<Vec<String>>,
    },
    Join {
        table: String,
        join: String,
        /// `None` if the default (the primary key) works.
        columns: Option<(String, String)>,
    },
    /// A table that can't be configured automatically.
    Skipped { table: String, reason: String },
}

/// Decides how to copy the tables of the schema, in order: `version`, the `sdss_id`
/// tables, `catalog`, the `catalog_to_<name>` tables and the `<name>` tables.
fn entries(tables: &BTreeMap<String, TableInfo>) -> anyhow::Result<Vec<Entry>> {
    match tables.get("catalog") {
        None => bail!("there is no catalog table"),
        Some(catalog) if !catalog.has_column("catalogid") => {
            bail!("the catalog table has no catalogid column")
        }
        Some(_) => {}
    }
    let mut catalog_to = Vec::new();
    // If there is a catalog_to_version table, version is joined with it instead.
    if let Some(version) = tables.get(VERSION_TABLE)
        && !tables.contains_key(&format!("{CATALOG_TO}{VERSION_TABLE}"))
    {
        catalog_to.push(match version.primary_key {
            Some(_) => Entry::All {
                table: VERSION_TABLE.into(),
            },
            None => Entry::Skipped {
                table: VERSION_TABLE.into(),
                reason: "has no primary key; give its key".into(),
            },
        });
    }
    for name in SDSS_ID_TABLES {
        let Some(info) = tables.get(name) else {
            continue;
        };
        catalog_to.push(match info.primary_key {
            Some(_) => Entry::All { table: name.into() },
            None => Entry::Skipped {
                table: name.into(),
                reason: "has no primary key; give its key".into(),
            },
        });
    }
    catalog_to.push(Entry::Catalogid {
        table: "catalog".into(),
        key: None,
    });
    let mut matched = Vec::new();

    for (c2x_name, c2x) in tables
        .iter()
        .filter(|(name, _)| name.starts_with(CATALOG_TO))
    {
        let name = &c2x_name[CATALOG_TO.len()..];
        if !c2x.has_column("catalogid") {
            catalog_to.push(Entry::Skipped {
                table: c2x_name.clone(),
                reason: "has no catalogid column".into(),
            });
            continue;
        }
        let x = tables.get(name);
        let x_key = x.and_then(TableInfo::single_key);

        // Column of catalog_to_<name> matched with the primary key of <name>.
        let link = x_key.and_then(|key| {
            if c2x.has_column(key) {
                Some(key)
            } else if c2x.has_column(TARGET_ID) {
                Some(TARGET_ID)
            } else {
                None
            }
        });

        // Without a primary key, the default key of catalog_to_<name> is catalogid and
        // the column named like the primary key of <name>.
        let key = if c2x.primary_key.is_some() || (link.is_some() && link == x_key) {
            Some(None)
        } else if c2x.has_column(TARGET_ID) {
            Some(Some(vec!["catalogid".into(), TARGET_ID.into()]))
        } else {
            None
        };
        match key {
            Some(key) => catalog_to.push(Entry::Catalogid {
                table: c2x_name.clone(),
                key,
            }),
            None => catalog_to.push(Entry::Skipped {
                table: c2x_name.clone(),
                reason: "has no primary key, and no column to use as key with catalogid; \
                         give its key"
                    .into(),
            }),
        }

        let Some(x) = x else { continue };
        let entry = match (x_key, link) {
            (Some(key), Some(link)) => Entry::Join {
                table: name.to_owned(),
                join: c2x_name.clone(),
                columns: (key != link).then(|| (key.to_owned(), link.to_owned())),
            },
            (Some(key), None) => Entry::Skipped {
                table: name.to_owned(),
                reason: format!(
                    "{c2x_name} has no {key} or {TARGET_ID} column; give the left and right \
                     columns"
                ),
            },
            (None, _) => Entry::Skipped {
                table: name.to_owned(),
                reason: match &x.primary_key {
                    Some(key) => format!("its primary key has {} columns", key.len()),
                    None => "it has no primary key".into(),
                } + "; give the left and right columns and the key",
            },
        };
        matched.push(entry);
    }
    catalog_to.extend(matched);
    Ok(catalog_to)
}

/// Generates the configuration for the catalogue `schema` of the source.
pub fn generate(
    tables: &BTreeMap<String, TableInfo>,
    schema: &str,
    source: &Server,
) -> anyhow::Result<String> {
    let entries = entries(tables)?;
    let qualified = |name: &str| yaml_string(&format!("{schema}.{name}"));

    let mut yaml = String::new();
    let _ = writeln!(
        yaml,
        "# sdss-db-subset configuration generated by v{} from the {schema} schema of the\n\
         # {source}.\n\
         #\n\
         # The version, sdss_id_flat and sdss_id_to_catalog tables are copied whole\n\
         # (mode: all). catalog and the catalog_to_<name> tables are subset by the catalogids\n\
         # in targetdb.target (add `target: schema.table` to use another table). Each\n\
         # <name> table is subset by the rows that join with its catalog_to_<name> table.\n\
         # Tables that couldn't be configured automatically are commented out. Remove the\n\
         # tables that don't need to be copied, and add with `mode: all` the other tables\n\
         # to copy whole.\n\
         \n\
         tables:",
        env!("CARGO_PKG_VERSION")
    );
    let mut section = "";
    for entry in &entries {
        let (table, this_section) = match entry {
            Entry::All { table } => (table, "all"),
            Entry::Join { table, .. } => (table, "join"),
            Entry::Catalogid { table, .. } | Entry::Skipped { table, .. } => (
                table,
                if is_catalogid_table(table) {
                    "catalogid"
                } else if is_all_table(table) {
                    "all"
                } else {
                    "join"
                },
            ),
        };
        if !section.is_empty() && this_section != section {
            yaml.push('\n');
        }
        section = this_section;
        match entry {
            Entry::All { .. } => {
                let _ = writeln!(
                    yaml,
                    "  - table: {}\n    mode: all",
                    qualified(table)
                );
            }
            Entry::Catalogid { key, .. } => {
                let _ = writeln!(
                    yaml,
                    "  - table: {}\n    mode: catalogid",
                    qualified(table)
                );
                if let Some(key) = key {
                    let _ = writeln!(yaml, "    key: {}", yaml_list(key));
                }
            }
            Entry::Join { join, columns, .. } => {
                let _ = writeln!(
                    yaml,
                    "  - table: {}\n    mode: join\n    join: {}",
                    qualified(table),
                    qualified(join)
                );
                if let Some((left, right)) = columns {
                    let _ = writeln!(
                        yaml,
                        "    left: {}\n    right: {}",
                        yaml_string(left),
                        yaml_string(right)
                    );
                }
            }
            Entry::Skipped { reason, .. } => {
                let mode = if this_section == "catalogid" || this_section == "all" {
                    this_section.to_owned()
                } else {
                    format!(
                        "join\n  #   join: {}",
                        qualified(&format!("{CATALOG_TO}{table}"))
                    )
                };
                let _ = writeln!(
                    yaml,
                    "  # {table}: {reason}.\n  # - table: {}\n  #   mode: {mode}",
                    qualified(table)
                );
            }
        }
    }

    // A generated file that doesn't parse would be a bug here.
    Config::parse(&yaml).context("the generated configuration is invalid")?;
    Ok(yaml)
}

/// A YAML scalar for an identifier: plain if it only has safe characters.
fn yaml_string(s: &str) -> String {
    let plain = !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.')
        && s.chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_');
    if plain {
        s.to_owned()
    } else {
        format!("'{}'", s.replace('\'', "''"))
    }
}

fn yaml_list(items: &[String]) -> String {
    let items: Vec<String> = items.iter().map(|item| yaml_string(item)).collect();
    format!("[{}]", items.join(", "))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::config::Mode;

    fn table(columns: &[&str], key: Option<&[&str]>) -> TableInfo {
        TableInfo {
            columns: columns.iter().map(|c| c.to_string()).collect(),
            primary_key: key.map(|key| key.iter().map(|c| c.to_string()).collect()),
        }
    }

    fn schema() -> BTreeMap<String, TableInfo> {
        [
            (
                "catalog",
                table(&["catalogid", "ra"], Some(&["catalogid"])),
            ),
            // Linked by a column named like the primary key.
            (
                "catalog_to_gaia",
                table(&["catalogid", "source_id"], None),
            ),
            (
                "gaia",
                table(&["source_id", "mag"], Some(&["source_id"])),
            ),
            // Linked by target_id.
            (
                "catalog_to_tic",
                table(&["catalogid", "target_id"], None),
            ),
            ("tic", table(&["id", "x"], Some(&["id"]))),
            // <name> without a primary key.
            (
                "catalog_to_xp",
                table(&["catalogid", "target_id"], None),
            ),
            ("xp", table(&["source_id"], None)),
            // Without <name>, with a primary key.
            (
                "catalog_to_gone",
                table(&["catalogid", "pk"], Some(&["pk"])),
            ),
            // Without <name> nor a usable key.
            (
                "catalog_to_bad",
                table(&["catalogid", "other"], None),
            ),
            ("unrelated", table(&["a"], None)),
            (
                "sdss_id_flat",
                table(&["sdss_id", "catalogid", "pk"], Some(&["pk"])),
            ),
            ("version", table(&["id", "plan"], Some(&["id"]))),
            // Without a primary key.
            (
                "sdss_id_to_catalog",
                table(&["sdss_id", "catalogid"], None),
            ),
        ]
        .into_iter()
        .map(|(name, info)| (name.to_owned(), info))
        .collect()
    }

    #[test]
    fn generated() {
        let server = Server::new(
            "source",
            "postgresql://u@h/db",
            Duration::from_secs(1),
        )
        .unwrap();
        let yaml = generate(&schema(), "catalogdb", &server).unwrap();
        let config = Config::parse(&yaml).unwrap();
        let tables: Vec<String> = config.tables.iter().map(|t| t.table.name.clone()).collect();
        assert_eq!(
            tables,
            [
                "version",
                "sdss_id_flat",
                "catalog",
                "catalog_to_gaia",
                "catalog_to_gone",
                "catalog_to_tic",
                "catalog_to_xp",
                "gaia",
                "tic"
            ]
        );
        let get = |name: &str| config.tables.iter().find(|t| t.table.name == name).unwrap();

        assert_eq!(get("catalog_to_gaia").key, None);
        assert_eq!(get("catalog_to_gone").key, None);
        assert_eq!(
            get("catalog_to_tic").key.as_deref(),
            Some(&["catalogid".to_owned(), "target_id".to_owned()][..])
        );
        assert_eq!(
            get("gaia").mode,
            Mode::Join {
                join: TableName::new("catalogdb", "catalog_to_gaia"),
                left: None,
                right: None
            }
        );
        assert_eq!(
            get("tic").mode,
            Mode::Join {
                join: TableName::new("catalogdb", "catalog_to_tic"),
                left: Some("id".into()),
                right: Some("target_id".into())
            }
        );
        assert_eq!(get("version").mode, Mode::All { filter: None });
        assert_eq!(
            get("sdss_id_flat").mode,
            Mode::All { filter: None }
        );
        assert_eq!(get("sdss_id_flat").key, None);
        assert!(yaml.contains(
            "  # sdss_id_to_catalog: has no primary key; give its key.\n  # - table: catalogdb.sdss_id_to_catalog\n  #   mode: all\n"
        ));
        assert!(yaml.contains("  # catalog_to_bad: has no primary key"));
        assert!(yaml.contains("  # xp: it has no primary key"));
        assert!(yaml.contains("  #   join: catalogdb.catalog_to_xp"));
    }

    #[test]
    fn sdss_id_tables_are_optional() {
        let mut tables = schema();
        tables.remove("sdss_id_flat");
        tables.remove("sdss_id_to_catalog");
        let entries = entries(&tables).unwrap();
        assert!(!entries.iter().any(|entry| matches!(
            entry,
            Entry::All { table } | Entry::Skipped { table, .. }
                if table.starts_with("sdss_id")
        )));
    }

    #[test]
    fn version_table() {
        // Without a primary key, it is commented out.
        let mut tables = schema();
        tables.insert("version".into(), table(&["id"], None));
        let server = Server::new(
            "source",
            "postgresql://u@h/db",
            Duration::from_secs(1),
        )
        .unwrap();
        let yaml = generate(&tables, "catalogdb", &server).unwrap();
        assert!(yaml.contains(
            "  # version: has no primary key; give its key.\n  # - table: catalogdb.version\n  #   mode: all\n"
        ));

        // Optional.
        tables.remove("version");
        let entries = entries(&tables).unwrap();
        assert!(matches!(&entries[0], Entry::All { table } if table == "sdss_id_flat"));
    }

    #[test]
    fn needs_catalog() {
        let mut tables = schema();
        tables.remove("catalog");
        assert!(entries(&tables).is_err());
    }

    #[test]
    fn quoting() {
        assert_eq!(yaml_string("catalogdb.gaia"), "catalogdb.gaia");
        assert_eq!(yaml_string("a b"), "'a b'");
        assert_eq!(yaml_string("1x"), "'1x'");
        assert_eq!(yaml_string("it's"), "'it''s'");
    }
}
