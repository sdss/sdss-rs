//! Command-line interface definition.

use std::path::PathBuf;

use clap::Parser;
use sdss_db::TableName;

/// Copies from a source to a destination database the rows of large catalogue tables
/// that are associated with a set of targets, skipping rows that already exist on the
/// destination.
///
/// The tables to copy and how each one is subset are defined in a YAML configuration
/// file (see `config.example.yaml`). In `catalogid` mode, a table is subset by the
/// catalogids in a target table (by default `targetdb.target`). In `join` mode, by the
/// rows that join with the subset of a table defined earlier in the file.
///
/// Before copying anything, the configuration is checked against both databases: the
/// tables must have the same column names and types on both (indexes and primary keys
/// may differ), and every statement of the copy is tried without changing anything.
///
/// For each table the subset is streamed with `COPY` into a temporary table on the
/// destination, and then inserted into the final table, skipping rows whose key is
/// already there. Autovacuum is disabled on the destination tables during the copy and
/// then restored to its original setting.
///
/// With `--generate-config`, writes instead a configuration with the `catalog`,
/// `catalog_to_<name>` and `<name>` tables of the source, without copying anything.
///
/// Connection URIs follow the libpq format (`postgresql://user@host:port/dbname` or
/// `host=... user=... dbname=...`). Passwords not included in the URI are read from
/// `~/.pgpass` (or the file pointed to by `PGPASSFILE`).
#[derive(Debug, Parser)]
#[command(version, about, long_about)]
pub struct Cli {
    /// YAML file with the tables to copy (`-` for standard input).
    #[arg(
        value_name = "CONFIG",
        required_unless_present = "generate_config",
        conflicts_with = "generate_config"
    )]
    pub config: Option<PathBuf>,

    /// Connection URI for the source database, where rows are read from.
    #[arg(
        short,
        long,
        env = "SDSS_DB_SUBSET_SOURCE",
        value_name = "URI",
        hide_env_values = true
    )]
    pub source: String,

    /// Connection URI for the destination database, where rows are inserted.
    #[arg(
        short,
        long,
        env = "SDSS_DB_SUBSET_DESTINATION",
        value_name = "URI",
        hide_env_values = true,
        required_unless_present = "generate_config"
    )]
    pub destination: Option<String>,

    /// Write a configuration file with the `catalog` table and all the
    /// `catalog_to_<name>` and `<name>` tables of the source to FILE (`-` for standard
    /// output), and exit. Tables that can't be configured automatically are written
    /// commented out. Only needs `--source`. An existing file is not overwritten.
    #[arg(long, value_name = "FILE")]
    pub generate_config: Option<PathBuf>,

    /// Schema of the catalogue tables, for `--generate-config` [default: catalogdb].
    #[arg(long, value_name = "SCHEMA")]
    pub catalog_schema: Option<String>,

    /// Create the tables that don't exist on the destination, with the columns, primary
    /// key and indexes of the source table, but no foreign keys. The primary key is
    /// created before the copy and the other indexes after it. Without this option, a
    /// table missing on the destination is an error.
    #[arg(long)]
    pub create_tables: bool,

    /// Run `VACUUM (FREEZE, ANALYZE)` on each table after all the tables are copied.
    #[arg(long)]
    pub vacuum: bool,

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

    /// Use text instead of binary `COPY`.
    #[arg(long)]
    pub text: bool,

    /// `work_mem` for the insert on the destination (e.g. `1GB`), so that the anti-join
    /// with the final table can be done in memory. Uses the server default if not set.
    #[arg(long, env = "SDSS_DB_SUBSET_WORK_MEM", value_name = "SIZE")]
    pub work_mem: Option<String>,

    /// Maximum parallel workers for each query on the source
    /// (`max_parallel_workers_per_gather`). Also lowers `min_parallel_index_scan_size`,
    /// so that the planner uses more than the few workers it would choose from the size
    /// of a chunk's index range: about 9 for chunks of 1,000,000 catalogids. More workers
    /// keep more reads in flight, which speeds up chunks whose rows have to be read from
    /// disk. The total is limited by `max_parallel_workers` on the server. Uses the server
    /// defaults if not set.
    #[arg(long, env = "SDSS_DB_SUBSET_SOURCE_WORKERS", value_name = "N")]
    pub source_workers: Option<u32>,

    /// File that records the chunks copied, one line per chunk committed on the
    /// destination. Chunks already in the file are skipped, so a run that was stopped
    /// can be resumed without reading their rows again. Created if it doesn't exist.
    #[arg(long, env = "SDSS_DB_SUBSET_PROGRESS", value_name = "FILE")]
    pub progress: Option<PathBuf>,

    /// Tables of the configuration not to copy (`schema.table`; repeat the option or
    /// separate them with commas). They are still checked and can be joined with, but
    /// are otherwise left untouched on the destination. Useful to resume a run without
    /// going over the tables already copied.
    #[arg(
        long,
        value_name = "TABLE",
        value_delimiter = ',',
        value_parser = crate::config::parse_table_name
    )]
    pub skip: Vec<TableName>,

    /// Check the configuration and print the SQL that would be run for each table,
    /// without copying anything.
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

    /// Show debug output: the SQL statements, the catalogid range of each chunk and the
    /// time of each step.
    #[arg(long, alias = "verbose", short_alias = 'v')]
    pub debug: bool,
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
    fn required() {
        // The URIs have no defaults (unless set in the environment).
        if std::env::var_os("SDSS_DB_SUBSET_SOURCE").is_none() {
            assert!(Cli::try_parse_from(["sdss-db-subset", "c.yaml", "-d", "x"]).is_err());
        }
        assert!(Cli::try_parse_from(["sdss-db-subset", "-s", "x", "-d", "y"]).is_err());

        let cli = Cli::try_parse_from(["sdss-db-subset", "c.yaml", "-s", "x", "-d", "y"]).unwrap();
        assert_eq!(cli.config, Some(PathBuf::from("c.yaml")));
        assert_eq!(cli.source, "x");
        assert_eq!(cli.destination.as_deref(), Some("y"));
        assert!(!cli.create_tables && !cli.vacuum && !cli.dry_run);
        assert_eq!(cli.chunk_size, 1_000_000);
        assert!(!cli.debug);
    }

    #[test]
    fn debug() {
        // -v and --verbose are kept as aliases of --debug.
        for flag in ["--debug", "--verbose", "-v"] {
            let cli = Cli::try_parse_from(["sdss-db-subset", "c.yaml", "-s", "x", "-d", "y", flag])
                .unwrap();
            assert!(cli.debug, "{flag}");
        }
    }

    #[test]
    fn generate_config() {
        let cli =
            Cli::try_parse_from(["sdss-db-subset", "-s", "x", "--generate-config", "-"]).unwrap();
        assert_eq!(cli.generate_config, Some(PathBuf::from("-")));
        assert_eq!(cli.catalog_schema, None);
        // No configuration file to read.
        assert!(
            Cli::try_parse_from([
                "sdss-db-subset",
                "c.yaml",
                "-s",
                "x",
                "--generate-config",
                "-"
            ])
            .is_err()
        );
    }
}
