//! `sdss-skies`: tools to find and characterise valid sky positions for SDSS-VI.

mod catalogue;
mod chunk;
mod cli;
mod config;
mod mask;
mod output;
mod sources;

use std::time::Duration;

use anyhow::{Context, bail};
use clap::Parser;
use simplelog::{ColorChoice, ConfigBuilder, LevelFilter, TermLogger, TerminalMode};

use crate::cli::{Cli, Command, MaskArgs};
use crate::config::Config;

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
            .add_filter_allow_str("sdss_db")
            .set_thread_level(LevelFilter::Off)
            .build(),
        TerminalMode::Stderr,
        ColorChoice::Auto,
    )?;
    log::info!(
        "Starting sdss-skies v{}",
        env!("CARGO_PKG_VERSION")
    );

    match cli.command {
        Command::Mask(args) => run_mask(args),
    }
}

fn run_mask(args: MaskArgs) -> anyhow::Result<()> {
    if let Some(names) = &args.generate_config {
        print!("{}", config::generate(names)?);
        return Ok(());
    }
    // Required by the CLI without --generate-config.
    let Some(config_path) = &args.config else {
        bail!("CONFIG is required");
    };
    let mut config = Config::load(config_path)?;
    config.set_orders(args.order, args.chunk_order)?;
    if let Some(radius) = args.fibre_radius {
        config.fibre_radius = radius;
    }
    if let Some(epoch) = args.epoch {
        if !epoch.is_finite() {
            bail!("invalid epoch {epoch}");
        }
        config.epoch = Some(epoch);
    }
    let Some(output) = args.output.or_else(|| config.output.clone()) else {
        bail!("no output file: set output in the configuration or use --output");
    };
    let workers = match args.workers {
        Some(0) => bail!("--workers must be at least 1"),
        Some(workers) => workers,
        None => std::thread::available_parallelism()
            .context("failed to get the number of CPUs")?
            .get(),
    };

    let options = mask::Options {
        output,
        workers,
        chunks: args.chunks,
        overwrite: args.overwrite,
        hats_cache_rows: args.hats_cache_rows,
        connect_timeout: Duration::from_secs(args.connect_timeout),
    };
    mask::run(&config, &options)
}
