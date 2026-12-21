//! What the commands that process the sky in chunks share: the options of a run, opening
//! the readers of the catalogues, reading the sources around a chunk, computing the chunks
//! in parallel while writing them in order, and the output file.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, bail};
use rayon::prelude::*;
use sdss_db::Server;

use crate::catalogue::{Exclusion, exclusions};
use crate::chunk::Chunk;
use crate::config::{Config, Location, SourceConfig};
use crate::sources::database::DatabaseReader;
use crate::sources::hats::HatsReader;
use crate::sources::parquet::ParquetReader;
use crate::sources::{Cone, Readers, SourceReader};

/// How often the progress is logged.
const PROGRESS_INTERVAL: Duration = Duration::from_secs(60);

/// Options of a run that are not in the configuration file.
#[derive(Debug, Clone)]
pub struct Options {
    pub output: PathBuf,
    pub workers: usize,
    /// Compute only these chunks, instead of the whole sky.
    pub chunks: Option<Vec<u64>>,
    pub overwrite: bool,
    /// Maximum number of rows in the cache of HATS partitions.
    pub hats_cache_rows: usize,
    pub connect_timeout: Duration,
}

/// The current date as a Julian year.
pub fn current_julian_year() -> f64 {
    let unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_secs_f64());
    let jd = unix / 86_400.0 + 2_440_587.5;
    2000.0 + (jd - 2_451_545.0) / 365.25
}

/// Opens the readers of the catalogues.
pub fn open_readers(config: &Config, options: &Options) -> anyhow::Result<Readers> {
    let uses = |f: fn(&Location) -> bool| config.catalogues.iter().any(|c| f(&c.location));
    let mut readers = Readers::default();

    if uses(|location| matches!(location, Location::Database(_))) {
        let Some(SourceConfig::Database { uri, .. }) = &config.source else {
            bail!("a catalogue is read from the database, but the source is not a database");
        };
        let server = Server::new("catalogue", uri, options.connect_timeout)?;
        log::info!("Reading catalogues from the {server}.");
        readers.database = Some(DatabaseReader::new(server)?);
    }
    if uses(|location| matches!(location, Location::Hats(_))) {
        readers.hats = Some(HatsReader::new(
            &config.catalogues,
            options.hats_cache_rows,
        )?);
    }
    if uses(|location| matches!(location, Location::Parquet(_))) {
        readers.parquet = Some(ParquetReader::new(&config.catalogues)?);
    }
    Ok(readers)
}

/// The chunks to compute: all of them, or those given, checked and in order.
pub fn chunk_list(config: &Config, chunks: Option<&[u64]>) -> anyhow::Result<Vec<u64>> {
    let count = Chunk::count(config.chunk_order);
    let Some(chunks) = chunks else {
        return Ok((0..count).collect());
    };
    let mut chunks = chunks.to_vec();
    if let Some(bad) = chunks.iter().find(|&&chunk| chunk >= count) {
        bail!(
            "chunk {bad} does not exist at chunk_order {} (there are {count})",
            config.chunk_order
        );
    }
    chunks.sort_unstable();
    chunks.dedup();
    Ok(chunks)
}

/// The exclusion discs of the sources of each catalogue (in the order of the
/// configuration) in a cone that contains the chunk and the margin around it, with their
/// positions propagated to `epoch`.
pub fn read_sources(
    config: &Config,
    reader: &impl SourceReader,
    epoch: f64,
    chunk: &Chunk,
) -> anyhow::Result<Vec<Vec<Exclusion>>> {
    let (lon, lat, radius) = chunk.cone();
    let cone = Cone {
        ra: lon.to_degrees(),
        dec: lat.to_degrees(),
        radius: radius.to_degrees() + config.margin / 3600.0,
    };
    config
        .catalogues
        .iter()
        .map(|catalogue| {
            let rows = reader.cone(catalogue, cone).with_context(|| {
                format!(
                    "failed to read {} for chunk {}",
                    catalogue.name, chunk.index
                )
            })?;
            Ok(exclusions(
                &catalogue.params,
                &rows,
                epoch,
                config.fibre_radius,
            ))
        })
        .collect()
}

/// Largest exclusion radius of some sources, in arcsec.
pub fn max_radius<'a>(discs: impl IntoIterator<Item = &'a Exclusion>) -> f64 {
    discs.into_iter().map(|d| d.radius).fold(0.0, f64::max)
}

/// Logs a warning, the first time it is called with `max_radius` larger than the margin,
/// that sources outside the margin may be missed.
pub fn warn_margin(warned: &mut bool, chunk: u64, max_radius: f64, margin: f64) {
    if max_radius > margin && !*warned {
        *warned = true;
        log::warn!(
            "Chunk {chunk} has a source with exclusion radius {max_radius:.1}\" larger than \
             the margin ({margin}\"): sources outside the margin may be missed. Increase \
             margin."
        );
    }
}

/// Fails if the output file exists and it should not be replaced.
pub fn check_output(options: &Options) -> anyhow::Result<()> {
    if options.output.exists() && !options.overwrite {
        bail!(
            "{} already exists; use --overwrite to replace it",
            options.output.display()
        );
    }
    Ok(())
}

/// Path of the file written during the run, renamed to `output` when it finishes.
pub fn partial_path(output: &Path) -> PathBuf {
    let mut name = output.as_os_str().to_owned();
    name.push(".partial");
    PathBuf::from(name)
}

/// Renames the file written during the run to `output`.
pub fn finish(partial: &Path, output: &Path) -> anyhow::Result<()> {
    std::fs::rename(partial, output).with_context(|| {
        format!(
            "failed to rename {} to {}",
            partial.display(),
            output.display()
        )
    })
}

/// Computes `chunks` with `compute`, in parallel with `workers` threads, and passes the
/// results to `consume` in batches, in the order of `chunks`. `consume` returns a status
/// that is appended to the progress messages (for example `, 52.1% valid`).
pub fn process_chunks<T: Send>(
    chunks: &[u64],
    workers: usize,
    compute: impl Fn(u64) -> anyhow::Result<T> + Sync,
    mut consume: impl FnMut(Vec<T>) -> anyhow::Result<String>,
) -> anyhow::Result<()> {
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(workers)
        .build()?;
    let batch_size = (workers * 4).max(1);
    let start = Instant::now();
    let mut last_log = Instant::now();
    let mut done = 0usize;

    for batch in chunks.chunks(batch_size) {
        let computed = pool.install(|| {
            batch
                .par_iter()
                .map(|&index| compute(index))
                .collect::<anyhow::Result<Vec<T>>>()
        })?;
        let status = consume(computed)?;

        done += batch.len();
        if last_log.elapsed() >= PROGRESS_INTERVAL || done == chunks.len() {
            last_log = Instant::now();
            let elapsed = start.elapsed().as_secs_f64();
            let remaining = elapsed / done as f64 * (chunks.len() - done) as f64;
            log::info!(
                "{done}/{} chunks ({:.1}%){status}; {} elapsed, {} remaining.",
                chunks.len(),
                100.0 * done as f64 / chunks.len() as f64,
                format_duration(elapsed),
                format_duration(remaining)
            );
        }
    }
    Ok(())
}

fn format_duration(seconds: f64) -> String {
    let seconds = seconds.round() as u64;
    format!(
        "{}:{:02}:{:02}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn julian_year() {
        let year = current_julian_year();
        assert!(year > 2024.0 && year < 2200.0, "{year}");
    }

    #[test]
    fn chunk_lists() {
        let config =
            Config::parse("source:\n  type: hats\n  root: /x\norder: 3\nchunk_order: 1\n").unwrap();
        assert_eq!(chunk_list(&config, None).unwrap().len(), 48);
        assert_eq!(
            chunk_list(&config, Some(&[5, 2, 5])).unwrap(),
            [2, 5]
        );
        assert!(chunk_list(&config, Some(&[48])).is_err());
    }

    #[test]
    fn chunks_are_consumed_in_order() {
        let chunks: Vec<u64> = (0..50).collect();
        let mut seen = Vec::new();
        process_chunks(
            &chunks,
            3,
            |index| Ok(index * 2),
            |batch| {
                seen.extend(batch);
                Ok(String::new())
            },
        )
        .unwrap();
        assert_eq!(
            seen,
            chunks.iter().map(|i| i * 2).collect::<Vec<_>>()
        );

        let err = process_chunks(
            &chunks,
            2,
            |index| {
                if index == 7 {
                    bail!("bad chunk")
                }
                Ok(index)
            },
            |_| Ok(String::new()),
        )
        .unwrap_err();
        assert!(err.to_string().contains("bad chunk"));
    }

    #[test]
    fn formatted_duration() {
        assert_eq!(format_duration(3725.4), "1:02:05");
    }
}
