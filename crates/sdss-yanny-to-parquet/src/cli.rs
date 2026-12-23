//! Command-line interface definition.

use std::num::NonZeroUsize;
use std::path::PathBuf;

use clap::Parser;

/// Converts Yanny parameter files (`.par`) to Parquet.
///
/// The header keywords become columns with the same value in all the rows, placed before
/// the columns of the structure, which are named `<structure>_<column>`. All the names
/// are converted to lowercase. Enumerations are converted to strings and arrays to lists.
///
/// The conversion fails if two columns would have the same name.
///
/// Each file is converted to a file with the same name and the extension `.parquet`, in
/// the same directory unless `--output-dir` is used. If a file cannot be converted, the
/// other ones are still converted, and the exit status is not zero.
///
/// If a file defines several structures, each one is written to its own file, named
/// `<output>_<structure>.parquet`, unless one is selected with `--structure`.
#[derive(Debug, Parser)]
#[command(version, about, long_about)]
pub struct Cli {
    /// Yanny files to convert.
    #[arg(required_unless_present = "file_list", value_name = "INPUT")]
    pub inputs: Vec<PathBuf>,

    /// File with a list of Yanny files to convert, one per line, in addition to those given
    /// as arguments. Use `-` to read the list from the standard input.
    ///
    /// Relative paths are relative to the current directory. Empty lines and lines that
    /// start with `#` are ignored.
    #[arg(short = 'l', long, value_name = "FILE")]
    pub file_list: Option<PathBuf>,

    /// Parquet file to write. Only valid with a single input file.
    #[arg(short, long, value_name = "FILE", conflicts_with = "output_dir")]
    pub output: Option<PathBuf>,

    /// Directory where to write the Parquet files. It is created if it does not exist.
    /// Defaults to the directory of each input file.
    #[arg(short = 'd', long, value_name = "DIR")]
    pub output_dir: Option<PathBuf>,

    /// Convert only this structure (case-insensitive).
    #[arg(short, long, value_name = "NAME")]
    pub structure: Option<String>,

    /// Name the columns of the structure `<column>` instead of `<structure>_<column>`.
    /// Fails if a header keyword has the same name as a column.
    #[arg(long)]
    pub no_structure_name: bool,

    /// Keep the original case of the names of the header keywords, structures and columns,
    /// instead of converting them to lowercase.
    #[arg(long)]
    pub keep_case: bool,

    /// Write all the header keywords as strings, instead of inferring if they are
    /// integers, floats or strings from their values.
    #[arg(long)]
    pub header_as_strings: bool,

    /// Replace this value with nulls, in the header and the structures, including the
    /// elements of arrays. Can be repeated.
    ///
    /// Numerical columns are compared as numbers (`-999` also matches `-999.0`, and `nan`
    /// is valid) and the other ones as text. Use `--null ""` for empty strings.
    #[arg(long = "null", value_name = "VALUE", allow_negative_numbers = true)]
    pub nulls: Vec<String>,

    /// Number of files to convert at the same time.
    #[arg(short, long, value_name = "N", default_value = "1")]
    pub jobs: NonZeroUsize,

    /// Overwrite the output files if they exist.
    #[arg(long)]
    pub overwrite: bool,

    /// Do not output anything, including warnings and errors. The exit status is still not
    /// zero if a file cannot be converted.
    #[arg(short, long, conflicts_with = "debug")]
    pub quiet: bool,

    /// Show debug messages, including the files written. By default, only warnings and
    /// errors are shown.
    #[arg(long)]
    pub debug: bool,
}
