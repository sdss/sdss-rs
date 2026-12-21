//! `sdss-confsummary-s3-watchdog`: watch a directory for Parquet `confSummary` files and
//! move them to an S3 bucket.

mod check;
mod cli;
mod interrupt;
mod s3;
mod summary;
mod watch;

use std::time::Duration;

use anyhow::{Context, bail};
use clap::Parser;
use simplelog::{ColorChoice, ConfigBuilder, LevelFilter, TermLogger, TerminalMode};

use crate::cli::Cli;
use crate::s3::{Client, Credentials, Endpoint};
use crate::watch::Watchdog;

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();

    let level = if cli.debug {
        LevelFilter::Debug
    } else {
        LevelFilter::Info
    };
    TermLogger::init(
        level,
        ConfigBuilder::new()
            .add_filter_allow_str(env!("CARGO_CRATE_NAME"))
            .set_thread_level(LevelFilter::Off)
            .build(),
        TerminalMode::Stderr,
        ColorChoice::Auto,
    )?;
    interrupt::install().context("failed to install the signal handler")?;

    let credentials = Credentials::new(cli.access_key.clone(), cli.secret_key.clone())?;
    let endpoint = cli
        .endpoint_url
        .clone()
        .unwrap_or_else(|| Endpoint::aws(&cli.region));
    let client = Client::new(
        cli.bucket.clone(),
        endpoint,
        cli.path_style,
        cli.region.clone(),
        credentials,
        Duration::from_secs(cli.timeout),
    );

    if cli.check {
        return check::check(&client);
    }
    let Some(directory) = cli.directory.clone() else {
        bail!("--directory is required");
    };
    if !directory.is_dir() {
        bail!("{} is not a directory", directory.display());
    }

    log::info!(
        "Starting sdss-confsummary-s3-watchdog v{}",
        env!("CARGO_PKG_VERSION")
    );
    log::info!(
        "Moving the confSummary files in {} to {}.",
        directory.display(),
        cli.bucket
    );

    let mut watchdog = Watchdog::new(
        client,
        directory,
        Duration::from_secs(cli.interval),
        Duration::from_secs(cli.min_age),
    );
    if cli.once {
        let failed = watchdog.poll();
        if failed > 0 {
            bail!("{failed} file(s) failed");
        }
        return Ok(());
    }
    watchdog.run();
    Ok(())
}
