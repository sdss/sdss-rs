//! Command-line interface definition.

use clap::Parser;
use sdss_db::TableName;

use crate::tables::{TableSpec, parse_table_name};

/// Default connection URI for the operations server (source).
pub const DEFAULT_OPERATIONS_URI: &str = "postgresql://sdss_user@operations.sdss.org:5432/sdss6db";

/// Default connection URI for the pipelines server (destination).
pub const DEFAULT_PIPELINES_URI: &str = "postgresql://sdss_user@pipelines.sdss.org:5432/sdss6db";

/// Default table whose `catalogid` values define the subset.
pub const DEFAULT_TARGET_TABLE: &str = "targetdb.target";

/// Copies to pipelines the rows of large catalogue tables on operations that are
/// associated with a catalogid in targetdb.target, skipping rows that already exist on
/// pipelines.
///
/// Tables with a `catalogid` column (`catalog`, `catalog_to_*`) are subset directly by
/// catalogid. Other tables (e.g. `gaia_dr3_source`) are subset through their
/// `catalog_to_*` table: only rows whose primary key is matched by a
/// `catalog_to_*` row with a catalogid in the target table are copied.
///
/// For each table the subset is streamed with `COPY` into a temporary table on
/// pipelines, and then inserted into the final table, skipping rows whose primary key is
/// already there. Each table is copied in its own transaction.
///
/// Connection URIs follow the libpq format (`postgresql://user@host:port/dbname` or
/// `host=... user=... dbname=...`). Passwords not included in the URI are read from
/// `~/.pgpass` (or the file pointed to by `PGPASSFILE`).
#[derive(Debug, Parser)]
#[command(version, about, long_about)]
pub struct Cli {
    /// Connection URI for the operations server, where rows are read from.
    #[arg(
        long,
        env = "SDSS_DB_SUBSET_OPERATIONS_URI",
        default_value = DEFAULT_OPERATIONS_URI,
        value_name = "URI",
        hide_env_values = true
    )]
    pub operations_uri: String,

    /// Connection URI for the pipelines server, where rows are inserted.
    #[arg(
        long,
        env = "SDSS_DB_SUBSET_PIPELINES_URI",
        default_value = DEFAULT_PIPELINES_URI,
        value_name = "URI",
        hide_env_values = true
    )]
    pub pipelines_uri: String,

    /// Table to copy, as `[schema.]table[:[schema.]catalog_to_table[:column]]`. The
    /// schema defaults to `catalogdb`. For tables without a `catalogid` column, rows
    /// are copied if `column` (by default, the primary key) is matched by
    /// `catalog_to_table`, which defaults to the table's entry in `table_links.txt` or
    /// else to `catalog_to_<table>`. Can be repeated or comma-separated; tables are
    /// copied in the order given. Replaces the default list of tables.
    #[arg(short, long = "table", value_name = "SPEC", value_delimiter = ',')]
    pub tables: Vec<TableSpec>,

    /// Table on operations whose `catalogid` values define the subset.
    #[arg(
        long,
        env = "SDSS_DB_SUBSET_TARGET_TABLE",
        default_value = DEFAULT_TARGET_TABLE,
        value_name = "TABLE",
        value_parser = parse_table_name
    )]
    pub target_table: TableName,

    /// Number of distinct catalogids of the target table in each chunk. Each chunk is
    /// copied and committed on its own, which limits the size of the temporary table
    /// and the length of transactions, and keeps finished chunks if a later one fails.
    /// 0 copies each table in a single chunk.
    #[arg(
        short,
        long,
        env = "SDSS_DB_SUBSET_CHUNK_SIZE",
        default_value_t = 1_000_000,
        value_name = "N"
    )]
    pub chunk_size: u64,

    /// Use text instead of binary `COPY`. Binary is faster but is only used when the
    /// column types match on both servers; otherwise text is used anyway.
    #[arg(long)]
    pub text: bool,

    /// `work_mem` for the insert on pipelines (e.g. `1GB`), so that the anti-join with
    /// the final table can be done in memory. Uses the server default if not set.
    #[arg(long, env = "SDSS_DB_SUBSET_WORK_MEM", value_name = "SIZE")]
    pub work_mem: Option<String>,

    /// Print the SQL that would be run for each table, without copying anything.
    #[arg(short = 'n', long)]
    pub dry_run: bool,

    /// Timeout, in seconds, to establish each database connection.
    #[arg(
        long,
        env = "SDSS_DB_SUBSET_CONNECT_TIMEOUT",
        default_value_t = 10,
        value_name = "SECONDS"
    )]
    pub connect_timeout: u64,

    /// Show debug output, including the SQL statements.
    #[arg(short, long)]
    pub verbose: bool,
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    use super::*;

    #[test]
    fn verify_cli() {
        Cli::command().debug_assert();
    }

    #[test]
    fn defaults() {
        let cli = Cli::try_parse_from(["sdss-db-subset"]).unwrap();
        assert_eq!(cli.operations_uri, DEFAULT_OPERATIONS_URI);
        assert_eq!(cli.pipelines_uri, DEFAULT_PIPELINES_URI);
        assert_eq!(
            cli.target_table,
            TableName::new("targetdb", "target")
        );
        assert!(cli.tables.is_empty());
        assert!(!cli.dry_run);
        assert_eq!(cli.chunk_size, 1_000_000);
    }

    #[test]
    fn tables_are_comma_separated() {
        let cli = Cli::try_parse_from([
            "sdss-db-subset",
            "--table",
            "catalog,gaia_dr3_source",
            "-t",
            "x.y:x.c2y",
        ])
        .unwrap();
        let tables: Vec<_> = cli.tables.iter().map(|t| t.table.clone()).collect();
        assert_eq!(
            tables,
            [
                TableName::new("catalogdb", "catalog"),
                TableName::new("catalogdb", "gaia_dr3_source"),
                TableName::new("x", "y"),
            ]
        );
        assert_eq!(
            cli.tables[2].catalog_to(),
            TableName::new("x", "c2y")
        );
    }
}
