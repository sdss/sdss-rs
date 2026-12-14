//! `sdss-db-replication-dashboard`: monitor the status of SDSS-VI database replication.

mod cli;
mod report;
mod state;
mod status;

use std::time::Duration;

use clap::Parser;
use sdss_db::Server;
use simplelog::{ColorChoice, ConfigBuilder, LevelFilter, TermLogger, TerminalMode};

use crate::cli::Cli;
use crate::report::Report;
use crate::state::State;
use crate::status::{Options, collect_flow};

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();

    let level = if cli.verbose {
        LevelFilter::Debug
    } else {
        LevelFilter::Info
    };
    TermLogger::init(
        level,
        ConfigBuilder::new()
            .add_filter_allow_str(env!("CARGO_CRATE_NAME"))
            .add_filter_allow_str("sdss_db")
            .build(),
        TerminalMode::Mixed,
        ColorChoice::Auto,
    )?;

    log::info!(
        "Starting sdss-db-replication-dashboard v{}",
        env!("CARGO_PKG_VERSION")
    );

    let connect_timeout = Duration::from_secs(cli.connect_timeout);
    let operations = Server::new("operations", &cli.operations_uri, connect_timeout)?;
    let pipelines = Server::new("pipelines", &cli.pipelines_uri, connect_timeout)?;
    let apo = Server::new("APO", &cli.apo_uri, connect_timeout)?;
    log::debug!("Servers: {operations}, {pipelines}, {apo}");

    let options = Options {
        subscriptions: cli.subscriptions.clone(),
        row_counts: cli.row_counts,
        count_timeout: Duration::from_secs(cli.count_timeout),
        mismatch_checks: cli.mismatch_checks,
        now: jiff::Timestamp::now().to_string(),
    };

    let state_path = cli.state_file.clone().or_else(state::default_path);
    let mut state = match &state_path {
        Some(path) => State::load(path),
        None => {
            log::warn!("Cannot determine the state file path; mismatches won't persist.");
            State::default()
        }
    };

    // The APO flows are not monitored yet. To populate them, replace the placeholders
    // with collect_flow(title, &source, &target, &options, &mut state).
    let flows = vec![
        collect_flow(
            "operations.sdss.org → pipelines.sdss.org",
            &operations,
            &pipelines,
            &options,
            &mut state,
        ),
        collect_flow(
            "operations.sdss.org → APO",
            &operations,
            &apo,
            &options,
            &mut state,
        ),
        collect_flow(
            "APO → operations.sdss.org",
            &apo,
            &operations,
            &options,
            &mut state,
        ),
    ];

    let path = Report::new(flows)
        .stale_after(cli.stale_after)
        .write(&cli.output_dir)?;
    log::info!("Wrote {}", path.display());

    // A failure to save the state only delays error detection; don't fail the run.
    if let Some(state_path) = &state_path {
        match state.save(state_path) {
            Ok(()) => log::debug!("Saved state to {}", state_path.display()),
            Err(err) => log::warn!("Failed to save state: {err:#}"),
        }
    }

    Ok(())
}
