//! Command-line interface definition.

use std::path::PathBuf;

use clap::Parser;
use sdss_db::count::CountMode;

/// Default connection URI for the operations server.
pub const DEFAULT_OPERATIONS_URI: &str = "postgresql://sdss_user@operations.sdss.org:5432/sdss6db";

/// Default connection URI for the pipelines server.
pub const DEFAULT_PIPELINES_URI: &str = "postgresql://sdss_user@pipelines.sdss.org:5432/sdss6db";

/// Default connection URI for the APO database server.
pub const DEFAULT_APO_URI: &str = "postgresql://sdss_user@sdss5-db.apo.nmsu.edu:5432/sdss6db";

/// Queries the SDSS-VI databases and writes a static HTML page with the status of the
/// logical replication between them.
///
/// Connection URIs follow the libpq format (`postgresql://user@host:port/dbname` or
/// `host=... user=... dbname=...`). Passwords not included in the URI are read from
/// `~/.pgpass` (or the file pointed to by `PGPASSFILE`).
#[derive(Debug, Parser)]
#[command(version, about, long_about)]
pub struct Cli {
    /// Connection URI for the operations server.
    #[arg(
        long,
        env = "REPLICATION_DASHBOARD_OPERATIONS_URI",
        default_value = DEFAULT_OPERATIONS_URI,
        value_name = "URI",
        hide_env_values = true
    )]
    pub operations_uri: String,

    /// Connection URI for the pipelines server.
    #[arg(
        long,
        env = "REPLICATION_DASHBOARD_PIPELINES_URI",
        default_value = DEFAULT_PIPELINES_URI,
        value_name = "URI",
        hide_env_values = true
    )]
    pub pipelines_uri: String,

    /// Connection URI for the APO server. Not queried yet: the APO flows are shown as
    /// "Not populated yet".
    #[arg(
        long,
        env = "REPLICATION_DASHBOARD_APO_URI",
        default_value = DEFAULT_APO_URI,
        value_name = "URI",
        hide_env_values = true
    )]
    pub apo_uri: String,

    /// Directory where `index.html` is written. Created if it does not exist.
    #[arg(
        short,
        long,
        env = "REPLICATION_DASHBOARD_OUTPUT_DIR",
        default_value = ".",
        value_name = "DIR"
    )]
    pub output_dir: PathBuf,

    /// Only report these subscriptions on the target database. Can be repeated or
    /// comma-separated. By default all subscriptions in the target database are used.
    #[arg(
        long = "subscription",
        env = "REPLICATION_DASHBOARD_SUBSCRIPTIONS",
        value_name = "NAME",
        value_delimiter = ','
    )]
    pub subscriptions: Vec<String>,

    /// How to obtain the number of rows of each table.
    #[arg(
        long,
        env = "REPLICATION_DASHBOARD_ROW_COUNTS",
        value_enum,
        default_value_t = CountMode::Exact
    )]
    pub row_counts: CountMode,

    /// Timeout, in seconds, for each exact row count. When a count times out the
    /// planner estimate is shown instead.
    #[arg(
        long,
        env = "REPLICATION_DASHBOARD_COUNT_TIMEOUT",
        default_value_t = 120,
        value_name = "SECONDS"
    )]
    pub count_timeout: u64,

    /// Timeout, in seconds, to establish each database connection.
    #[arg(
        long,
        env = "REPLICATION_DASHBOARD_CONNECT_TIMEOUT",
        default_value_t = 10,
        value_name = "SECONDS"
    )]
    pub connect_timeout: u64,

    /// File that keeps row count mismatches between runs. Defaults to
    /// `$XDG_STATE_HOME/sdss-db-replication-dashboard/state.json`, with
    /// `$XDG_STATE_HOME` defaulting to `~/.local/state`.
    #[arg(long, env = "REPLICATION_DASHBOARD_STATE_FILE", value_name = "FILE")]
    pub state_file: Option<PathBuf>,

    /// Consecutive checks with differing exact row counts after which a synced table
    /// is reported as an error. Before that, the mismatch is shown as a note, since it
    /// can be ordinary replication lag.
    #[arg(
        long,
        env = "REPLICATION_DASHBOARD_MISMATCH_CHECKS",
        default_value_t = 3,
        value_name = "N",
        value_parser = clap::value_parser!(u32).range(1..)
    )]
    pub mismatch_checks: u32,

    /// Minutes after which the page warns, when viewed, that it hasn't been updated.
    /// Set it to a few times the interval at which the dashboard runs.
    #[arg(
        long,
        env = "REPLICATION_DASHBOARD_STALE_AFTER",
        default_value_t = 60,
        value_name = "MINUTES"
    )]
    pub stale_after: u64,

    /// Show debug output.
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
        let cli = Cli::try_parse_from(["sdss-db-replication-dashboard"]).unwrap();
        assert_eq!(cli.operations_uri, DEFAULT_OPERATIONS_URI);
        assert_eq!(cli.pipelines_uri, DEFAULT_PIPELINES_URI);
        assert_eq!(cli.row_counts, CountMode::Exact);
        assert!(cli.subscriptions.is_empty());
    }

    #[test]
    fn subscriptions_are_comma_separated() {
        let cli = Cli::try_parse_from(["sdss-db-replication-dashboard", "--subscription", "a,b"])
            .unwrap();
        assert_eq!(cli.subscriptions, ["a", "b"]);
    }
}
