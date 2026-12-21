//! Command-line interface definition.

use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};

use crate::config::parse_fibre_radius;
use crate::sources::hats::DEFAULT_CACHE_ROWS;

/// Tools to find and characterise valid sky positions for SDSS-VI.
#[derive(Debug, Parser)]
#[command(version, about, long_about)]
pub struct Cli {
    /// Show debug messages.
    #[arg(long, global = true)]
    pub debug: bool,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    Mask(MaskArgs),
}

/// Computes an all-sky mask of the HEALPix pixels that are valid skies.
///
/// A pixel is a valid sky if its centre is not within the fibre radius of any source of
/// the catalogues, nor within the minimum separation of a bright source, as
/// `is_valid_sky` in `target_selection`. The catalogues, their parameters and where they
/// are read from (a database, HATS collections, or Parquet files) are defined in a YAML
/// configuration file (see `config.example.yaml`).
///
/// The mask is computed in chunks, the HEALPix cells at `chunk_order`, and written to a
/// Parquet file with a row per chunk and a bitmap of its pixels.
///
/// Connection URIs follow the libpq format (`postgresql://user@host:port/dbname`).
/// Passwords not included in the URI are read from `~/.pgpass` (or the file pointed to
/// by `PGPASSFILE`).
#[derive(Debug, Args)]
#[command(long_about)]
pub struct MaskArgs {
    /// YAML configuration file.
    #[arg(
        value_name = "CONFIG",
        required_unless_present = "generate_config",
        conflicts_with = "generate_config"
    )]
    pub config: Option<PathBuf>,

    /// Write to standard output a configuration for these built-in catalogues
    /// (separated by commas), read from the database with the default parameters, and
    /// exit.
    #[arg(long, value_delimiter = ',', value_name = "CATALOGUES")]
    pub generate_config: Option<Vec<String>>,

    /// Output Parquet file. Overrides `output` in the configuration.
    #[arg(short, long, value_name = "PATH")]
    pub output: Option<PathBuf>,

    /// Fibre radius in arcsec, or APO or LCO. Overrides `fibre_radius`.
    #[arg(long, value_name = "RADIUS", value_parser = parse_fibre_radius)]
    pub fibre_radius: Option<f64>,

    /// HEALPix order of the mask. Overrides `order`.
    #[arg(long)]
    pub order: Option<u8>,

    /// HEALPix order of the chunks. Overrides `chunk_order`.
    #[arg(long)]
    pub chunk_order: Option<u8>,

    /// Epoch of the mask as a Julian year. Overrides `epoch`.
    #[arg(long)]
    pub epoch: Option<f64>,

    /// Compute only these chunks (NESTED indices at the chunk order, separated by
    /// commas), for example to test the configuration.
    #[arg(long, value_delimiter = ',', value_name = "CHUNKS")]
    pub chunks: Option<Vec<u64>>,

    /// Number of chunks computed in parallel. Defaults to the number of CPUs.
    #[arg(short = 'j', long)]
    pub workers: Option<usize>,

    /// Replace the output file if it exists.
    #[arg(long)]
    pub overwrite: bool,

    /// Maximum number of rows of HATS partitions kept in memory.
    #[arg(long, default_value_t = DEFAULT_CACHE_ROWS, value_name = "ROWS")]
    pub hats_cache_rows: usize,

    /// Timeout in seconds to connect to the database.
    #[arg(long, default_value_t = 10, value_name = "SECONDS")]
    pub connect_timeout: u64,
}
