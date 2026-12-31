//! `sdss-confsummary-s3`: move the Parquet `confSummary` files to an S3 bucket, and sync
//! the bucket to a local directory.

mod check;
mod cli;
mod interrupt;
mod local_copy;
mod resolver;
mod s3;
mod summary;
mod sync;
mod watch;

use std::time::Duration;

use anyhow::{Context, bail};
use clap::Parser;
use simplelog::{ColorChoice, ConfigBuilder, LevelFilter, TermLogger, TerminalMode};

use crate::cli::{Cli, Command, S3Args, SyncArgs, WatchArgs};
use crate::local_copy::LocalCopy;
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

    match cli.command {
        Command::Watch(args) => watch(args),
        Command::Sync(args) => sync(args),
        Command::Check(args) => check::check(&client(&args.s3)?),
    }
}

/// Creates the client for the bucket.
fn client(args: &S3Args) -> anyhow::Result<Client> {
    let credentials = Credentials::new(args.access_key.clone(), args.secret_key.clone())?;
    let endpoint = args
        .endpoint_url
        .clone()
        .unwrap_or_else(|| Endpoint::aws(&args.region));
    Ok(Client::new(
        args.bucket.clone(),
        endpoint,
        args.path_style,
        args.region.clone(),
        credentials,
        Duration::from_secs(args.timeout),
    ))
}

fn watch(args: WatchArgs) -> anyhow::Result<()> {
    let client = client(&args.s3)?;
    if !args.directory.is_dir() {
        bail!("{} is not a directory", args.directory.display());
    }

    log::info!(
        "Starting sdss-confsummary-s3 v{} (watch)",
        env!("CARGO_PKG_VERSION")
    );
    log::info!(
        "Moving the confSummary files in {} to {}.",
        args.directory.display(),
        args.s3.bucket
    );
    let local_copy = args.local_copy.map(|directory| {
        log::info!(
            "Keeping a local copy of the files in {}.",
            directory.display()
        );
        let mut local_copy = LocalCopy::new(directory);
        // Not fatal: the files must be moved to the bucket even if they can't be copied.
        if let Err(err) = local_copy.check() {
            log::error!("The local copies will fail until this is fixed: {err:#}.");
        }
        local_copy
    });

    let mut watchdog = Watchdog::new(
        client,
        args.directory,
        Duration::from_secs(args.interval),
        Duration::from_secs(args.min_age),
        args.jobs as usize,
        local_copy,
    );
    if args.once {
        let failed = watchdog.poll();
        if failed > 0 {
            bail!("{failed} file(s) failed");
        }
        return Ok(());
    }
    watchdog.run();
    Ok(())
}

fn sync(args: SyncArgs) -> anyhow::Result<()> {
    let client = client(&args.s3)?;
    std::fs::create_dir_all(&args.directory)
        .with_context(|| format!("failed to create {}", args.directory.display()))?;
    log::info!(
        "Syncing {} to {}.",
        args.s3.bucket,
        args.directory.display()
    );
    sync::sync(&client, &args.directory, args.jobs as usize)
}
