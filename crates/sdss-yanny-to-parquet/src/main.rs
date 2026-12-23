//! `sdss-yanny-to-parquet`: converts Yanny parameter files to Parquet.

mod cli;
mod output;
mod yanny;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Mutex, PoisonError};
use std::{fs, io};

use anyhow::{Context, bail};
use clap::Parser;
use rayon::iter::{ParallelBridge, ParallelIterator};
use simplelog::{ColorChoice, ConfigBuilder, LevelFilter, TermLogger, TerminalMode};

use crate::cli::Cli;
use crate::output::{NullValue, Options};
use crate::yanny::{Table, Yanny};

fn main() -> anyhow::Result<ExitCode> {
    let cli = Cli::parse();

    let level = if cli.quiet {
        LevelFilter::Off
    } else if cli.debug {
        LevelFilter::Debug
    } else {
        LevelFilter::Warn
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

    match run(&cli) {
        // Returning the error would print it.
        Err(_) if cli.quiet => Ok(ExitCode::FAILURE),
        result => result.map(|()| ExitCode::SUCCESS),
    }
}

fn run(cli: &Cli) -> anyhow::Result<()> {
    let options = Options {
        structure_name: !cli.no_structure_name,
        keep_case: cli.keep_case,
        header_as_strings: cli.header_as_strings,
        nulls: cli.nulls.iter().map(|text| NullValue::new(text)).collect(),
    };
    let mut inputs = cli.inputs.clone();
    if let Some(list) = &cli.file_list {
        inputs.extend(read_file_list(list)?);
    }
    if inputs.is_empty() {
        bail!("there are no files to convert");
    }
    if cli.output.is_some() && inputs.len() > 1 {
        bail!("--output is only valid with one input file; use --output-dir");
    }

    let files: Vec<_> = inputs
        .iter()
        .map(|input| Ok((input.as_path(), output_path(cli, input)?)))
        .collect::<anyhow::Result<_>>()?;
    // Files from different directories can have the same name.
    let mut unique = HashSet::new();
    if let Some((_, output)) = files.iter().find(|(_, output)| !unique.insert(output)) {
        bail!(
            "several input files would be written to {}",
            output.display()
        );
    }

    if let Some(directory) = &cli.output_dir {
        fs::create_dir_all(directory)
            .with_context(|| format!("failed to create {}", directory.display()))?;
    }

    let claimed = Claimed::default();
    if let [(input, output)] = files.as_slice() {
        return convert(cli, input, output, &options, &claimed);
    }
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(cli.jobs.get())
        .build()
        .context("failed to start the threads")?;
    // The files are taken in order, one by one, so that files that are close in the disk are
    // read at about the same time.
    let n_failed = pool.install(|| {
        files
            .iter()
            .par_bridge()
            .filter(|(input, output)| {
                log::debug!("Converting {}.", input.display());
                let result = convert(cli, input, output, &options, &claimed);
                if let Err(error) = &result {
                    log::error!("{}: {error:#}", input.display());
                }
                result.is_err()
            })
            .count()
    });
    if n_failed > 0 {
        bail!(
            "{n_failed} of {} files could not be converted",
            files.len()
        );
    }
    Ok(())
}

/// The output files of the input files converted so far, or being converted. They cannot be
/// written for another input file, even with `--overwrite`.
#[derive(Default)]
struct Claimed(Mutex<HashSet<PathBuf>>);

impl Claimed {
    /// Claims some files, or fails if any of them is already claimed.
    fn claim<'a>(&self, paths: impl Iterator<Item = &'a PathBuf> + Clone) -> anyhow::Result<()> {
        let mut claimed = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(path) = paths.clone().find(|path| claimed.contains(*path)) {
            bail!(
                "{} is also the output of another input file",
                path.display()
            );
        }
        claimed.extend(paths.cloned());
        Ok(())
    }
}

/// Reads a list of files, one per line, from a file or, if it is `-`, the standard input.
fn read_file_list(path: &Path) -> anyhow::Result<Vec<PathBuf>> {
    let text = if path == Path::new("-") {
        io::read_to_string(io::stdin())
    } else {
        fs::read_to_string(path)
    }
    .with_context(|| {
        format!(
            "failed to read the list of files {}",
            path.display()
        )
    })?;
    Ok(text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(PathBuf::from)
        .collect())
}

/// The file to write for an input file, before adding the name of the structure if there
/// are several.
fn output_path(cli: &Cli, input: &Path) -> anyhow::Result<PathBuf> {
    if let Some(output) = &cli.output {
        return Ok(output.clone());
    }
    let output = input.with_extension("parquet");
    let Some(directory) = &cli.output_dir else {
        return Ok(output);
    };
    let name = output
        .file_name()
        .with_context(|| format!("{} is not a file", input.display()))?;
    Ok(directory.join(name))
}

/// Converts a file.
fn convert(
    cli: &Cli,
    input_path: &Path,
    output: &Path,
    options: &Options,
    claimed: &Claimed,
) -> anyhow::Result<()> {
    let input = input_path.display();
    let bytes = fs::read(input_path).with_context(|| format!("failed to read {input}"))?;
    let text = String::from_utf8(bytes).unwrap_or_else(|error| {
        log::warn!("{input} is not valid UTF-8. Replacing the invalid characters.");
        String::from_utf8_lossy(error.as_bytes()).into_owned()
    });
    let yanny = Yanny::parse(&text).with_context(|| format!("failed to parse {input}"))?;
    for warning in &yanny.warnings {
        log::warn!("{input}: {warning}.");
    }
    log::debug!(
        "{input} has {} header keywords and {} structures.",
        yanny.header.len(),
        yanny.tables.len()
    );
    if yanny.header.is_empty() && yanny.tables.is_empty() {
        bail!("{input} has no header keywords or structures");
    }

    let outputs = outputs(&yanny, output, cli.structure.as_deref())?;

    claimed.claim(outputs.iter().map(|(path, _)| path))?;

    // Check all the files before writing any of them.
    for (path, table) in &outputs {
        output::check(&yanny.header, *table, options)?;
        if !path.exists() {
            continue;
        }
        if path.canonicalize()? == input_path.canonicalize()? {
            bail!("the output file is the input file, {input}");
        }
        if !cli.overwrite {
            bail!(
                "{} already exists; use --overwrite to replace it",
                path.display()
            );
        }
    }

    for (path, table) in outputs {
        if let Some(table) = table
            && table.n_rows == 0
        {
            log::warn!(
                "Structure {} has no rows. The values of the header are not kept in {}.",
                table.name,
                path.display()
            );
        }
        output::write(&path, &yanny.header, table, options)?;
        log::debug!(
            "Wrote {} ({} rows).",
            path.display(),
            table.map_or(1, |table| table.n_rows)
        );
    }
    Ok(())
}

/// The files to write and the structure in each of them, if any.
fn outputs<'a>(
    yanny: &'a Yanny,
    output: &Path,
    structure: Option<&str>,
) -> anyhow::Result<Vec<(PathBuf, Option<&'a Table>)>> {
    if let Some(name) = structure {
        let table = yanny
            .tables
            .iter()
            .find(|table| table.name.to_uppercase() == name.to_uppercase())
            .with_context(|| {
                let names: Vec<_> = yanny.tables.iter().map(|t| t.name.as_str()).collect();
                format!(
                    "there is no structure {name:?}; the file has: {}",
                    names.join(", ")
                )
            })?;
        return Ok(vec![(output.to_owned(), Some(table))]);
    }
    Ok(match yanny.tables.as_slice() {
        [] => vec![(output.to_owned(), None)],
        [table] => vec![(output.to_owned(), Some(table))],
        tables => tables
            .iter()
            .map(|table| (structure_path(output, &table.name), Some(table)))
            .collect(),
    })
}

/// Adds the name of a structure, in lowercase, to the name of a file:
/// `dir/file.parquet` becomes `dir/file_<structure>.parquet`.
fn structure_path(output: &Path, structure: &str) -> PathBuf {
    let mut name = output.file_stem().unwrap_or_default().to_owned();
    name.push(format!("_{}", structure.to_lowercase()));
    if let Some(extension) = output.extension() {
        name.push(".");
        name.push(extension);
    }
    output.with_file_name(name)
}
