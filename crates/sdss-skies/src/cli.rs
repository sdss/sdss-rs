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
    CreateCatalogue(CatalogueArgs),
    Check(CheckArgs),
}

/// Computes an all-sky mask of the HEALPix pixels that are valid skies.
///
/// A pixel is not a valid sky if it contains a source of the catalogues or overlaps the
/// exclusion disc of a bright source, as `get_sky_table` in `target_selection`. With
/// `pixel_rule: centre`, it is not valid if its centre is within the fibre radius of any
/// source or the minimum separation of a bright source, as `is_valid_sky`. The
/// catalogues, their parameters and where they
/// are read from (a database, HATS collections, or Parquet files) are defined in a YAML
/// configuration file (see `mask.example.yaml`).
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
    #[command(flatten)]
    pub run: RunArgs,
}

/// Creates a catalogue of sky positions, a sample of the valid skies of each catalogue.
///
/// This replaces `create_sky_catalogue` in `target_selection`. The candidates are the
/// centres of the HEALPix pixels at `order` (by default 15, nside 32768), and a candidate
/// is a valid sky for a catalogue with the same rules (`pixel_rule`) as the mask. The sky
/// is processed
/// in chunks at `chunk_order` (by default 5, nside 32), each split in sampling pixels at
/// `sampling.order` (by default 8, nside 256). In each sampling pixel, a number of skies
/// is selected for each catalogue: first those selected for the reference catalogue that
/// are valid in it, then a random sample of the valid candidates weighted by the distance
/// to the nearest source, and then the invalid candidates farthest from a source.
///
/// The output is a Parquet file with a row for each sky selected for any catalogue, and
/// the flags and the distance to the nearest source of every catalogue. The catalogues,
/// their parameters, where they are read from, and the sampling parameters are defined in
/// a YAML configuration file (see `catalogue.example.yaml`).
///
/// Connection URIs follow the libpq format (`postgresql://user@host:port/dbname`).
/// Passwords not included in the URI are read from `~/.pgpass` (or the file pointed to
/// by `PGPASSFILE`).
#[derive(Debug, Args)]
#[command(long_about)]
pub struct CatalogueArgs {
    #[command(flatten)]
    pub run: RunArgs,

    /// Seed of the random sampling. Overrides `sampling.seed`.
    #[arg(long)]
    pub seed: Option<u64>,
}

/// Checks if a sky position is a valid sky, using a mask computed with `mask`.
///
/// Prints `true` to standard output if the pixel of the mask that contains the position is
/// a valid sky, and `false` if it is not. Fails if the mask does not cover the position,
/// because it was computed only for some chunks.
#[derive(Debug, Args)]
#[command(long_about)]
pub struct CheckArgs {
    /// Parquet file with the mask.
    #[arg(value_name = "MASK")]
    pub mask: PathBuf,

    /// Right ascension (ICRS), in degrees.
    #[arg(allow_negative_numbers = true)]
    pub ra: f64,

    /// Declination (ICRS), in degrees.
    #[arg(allow_negative_numbers = true)]
    pub dec: f64,
}

/// The options of the commands that process the sky in chunks.
#[derive(Debug, Args)]
pub struct RunArgs {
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

    /// Fibre radius in arcsec, or APO or LCO. Overrides `fibre_radius`. Only used with
    /// `pixel_rule: centre`.
    #[arg(long, value_name = "RADIUS", value_parser = parse_fibre_radius)]
    pub fibre_radius: Option<f64>,

    /// HEALPix order of the pixels of the mask or of the sky candidates. Overrides
    /// `order`.
    #[arg(long)]
    pub order: Option<u8>,

    /// HEALPix order of the chunks. Overrides `chunk_order`.
    #[arg(long)]
    pub chunk_order: Option<u8>,

    /// Epoch as a Julian year. Overrides `epoch`.
    #[arg(long)]
    pub epoch: Option<f64>,

    /// Compute only these chunks (NESTED indices at the chunk order, separated by
    /// commas), for example to test the configuration.
    #[arg(long, value_delimiter = ',', value_name = "CHUNKS")]
    pub chunks: Option<Vec<u64>>,

    /// Number of chunks computed in parallel. Defaults to the number of CPUs.
    #[arg(short = 'j', long)]
    pub workers: Option<usize>,

    /// Number of chunks per row group of the output file. Overrides `row_group_size`.
    #[arg(long, value_name = "CHUNKS")]
    pub row_group_size: Option<usize>,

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

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    use super::*;

    #[test]
    fn cli() {
        Cli::command().debug_assert();
        let cli = Cli::parse_from(["sdss-skies", "create-catalogue", "c.yaml", "--seed", "4"]);
        let Command::CreateCatalogue(args) = cli.command else {
            panic!("not create-catalogue");
        };
        assert_eq!(args.seed, Some(4));
        assert_eq!(args.run.config, Some(PathBuf::from("c.yaml")));

        let cli = Cli::parse_from(["sdss-skies", "mask", "--generate-config", "tycho2"]);
        let Command::Mask(args) = cli.command else {
            panic!("not mask");
        };
        assert_eq!(
            args.run.generate_config,
            Some(vec!["tycho2".to_owned()])
        );
        assert!(Cli::try_parse_from(["sdss-skies", "mask"]).is_err());

        let cli = Cli::parse_from(["sdss-skies", "check", "m.parquet", "45.5", "-30.2"]);
        let Command::Check(args) = cli.command else {
            panic!("not check");
        };
        assert_eq!(args.mask, PathBuf::from("m.parquet"));
        assert_eq!((args.ra, args.dec), (45.5, -30.2));
    }
}
