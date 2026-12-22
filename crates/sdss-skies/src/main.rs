//! `sdss-skies`: tools to find and characterise valid sky positions for SDSS-VI.

mod catalogue;
mod chunk;
mod cli;
mod config;
mod mask;
mod output;
mod runner;
mod sky_catalogue;
mod sky_output;
mod sources;

use std::time::Duration;

use anyhow::{Context, bail};
use clap::Parser;
use sdss_skies::SkyMask;
use simplelog::{ColorChoice, ConfigBuilder, LevelFilter, TermLogger, TerminalMode};

use crate::cli::{CheckArgs, Cli, Command, RunArgs};
use crate::config::{Config, Kind};
use crate::runner::Options;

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
        Command::Mask(args) => {
            let Some((config, options)) = prepare(args.run, Kind::Mask)? else {
                return Ok(());
            };
            mask::run(&config, &options)
        }
        Command::CreateCatalogue(args) => {
            let Some((mut config, options)) = prepare(args.run, Kind::Catalogue)? else {
                return Ok(());
            };
            if let (Some(seed), Some(sampling)) = (args.seed, config.sampling.as_mut()) {
                sampling.seed = Some(seed);
            }
            sky_catalogue::run(&config, &options)
        }
        Command::Check(args) => check(&args),
    }
}

/// Runs the `check` command.
fn check(args: &CheckArgs) -> anyhow::Result<()> {
    let mut mask = SkyMask::open(&args.mask)?;
    let Some(valid) = mask.is_valid(args.ra, args.dec)? else {
        bail!(
            "the mask {} does not cover ({}, {})",
            args.mask.display(),
            args.ra,
            args.dec
        );
    };
    println!("{valid}");
    Ok(())
}

/// Loads the configuration and applies the command-line options. Returns `None` if a
/// configuration was generated instead.
fn prepare(args: RunArgs, kind: Kind) -> anyhow::Result<Option<(Config, Options)>> {
    if let Some(names) = &args.generate_config {
        print!("{}", config::generate(names, kind)?);
        return Ok(None);
    }
    // Required by the CLI without --generate-config.
    let Some(config_path) = &args.config else {
        bail!("CONFIG is required");
    };
    let mut config = Config::load(config_path, kind)?;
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
    match args.row_group_size {
        Some(0) => bail!("--row-group-size must be at least 1"),
        Some(size) => config.row_group_size = size,
        None => {}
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

    let options = Options {
        output,
        workers,
        chunks: args.chunks,
        overwrite: args.overwrite,
        hats_cache_rows: args.hats_cache_rows,
        connect_timeout: Duration::from_secs(args.connect_timeout),
    };
    Ok(Some((config, options)))
}
