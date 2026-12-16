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
use crate::status::{FlowReport, Options, collect_flow};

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
    let apo = cli
        .apo_uri
        .as_deref()
        .map(|uri| Server::new("APO", uri, connect_timeout))
        .transpose()?;
    log::debug!("Servers: {operations}, {pipelines}");
    match &apo {
        Some(apo) => log::debug!("APO server: {apo}"),
        None => log::warn!("No APO URI set; the APO flows won't be queried."),
    }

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

    // Flows with a server that isn't configured are shown as placeholders.
    let flows = [
        (
            "operations.sdss.org → pipelines.sdss.org",
            Some(&operations),
            Some(&pipelines),
        ),
        (
            "operations.sdss.org → APO",
            Some(&operations),
            apo.as_ref(),
        ),
        (
            "APO → operations.sdss.org",
            apo.as_ref(),
            Some(&operations),
        ),
    ]
    .into_iter()
    .map(|(title, source, target)| match (source, target) {
        (Some(source), Some(target)) => collect_flow(title, source, target, &options, &mut state),
        _ => FlowReport::placeholder(title),
    })
    .collect();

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
