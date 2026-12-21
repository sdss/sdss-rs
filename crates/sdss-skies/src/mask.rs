//! The `mask` command: computes an all-sky mask of the HEALPix pixels that are valid
//! skies.
//!
//! The sky is split in chunks, the HEALPix cells at `chunk_order`, which are computed in
//! parallel. For each chunk, the sources of every catalogue in a cone that contains the
//! chunk and a margin around it are read, their positions propagated to the epoch of the
//! mask, and every pixel whose centre is within the exclusion radius of a source is
//! marked as not a valid sky (see [`crate::catalogue`]). The chunks are written in order
//! to a Parquet file (see [`crate::output`]).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, bail};
use rayon::prelude::*;
use sdss_db::Server;

use crate::catalogue::{Exclusion, exclusions};
use crate::chunk::Chunk;
use crate::config::{Config, Location, SourceConfig};
use crate::output::{ChunkMask, MaskWriter};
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
fn open_readers(config: &Config, options: &Options) -> anyhow::Result<Readers> {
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
fn chunk_list(config: &Config, chunks: Option<&[u64]>) -> anyhow::Result<Vec<u64>> {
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

/// The metadata stored in the mask file.
fn metadata(config: &Config, epoch: f64, n_chunks: usize) -> anyhow::Result<String> {
    let value = serde_json::json!({
        "version": env!("CARGO_PKG_VERSION"),
        "order": config.order,
        "chunk_order": config.chunk_order,
        "pixel_rule": "centre",
        "bit_order": "little",
        "fibre_radius": config.fibre_radius,
        "epoch": epoch,
        "margin": config.margin,
        "n_chunks": n_chunks,
        "complete": n_chunks as u64 == Chunk::count(config.chunk_order),
        "source": config.source,
        "catalogues": config.catalogues,
    });
    Ok(serde_json::to_string(&value)?)
}

/// The result of computing a chunk.
struct Computed {
    mask: ChunkMask,
    n_sources: usize,
    /// Largest exclusion radius of the sources, in arcsec.
    max_radius: f64,
}

/// Computes the mask of a chunk.
fn compute_chunk(
    config: &Config,
    reader: &impl SourceReader,
    epoch: f64,
    index: u64,
) -> anyhow::Result<Computed> {
    let chunk = Chunk::new(index, config.chunk_order, config.order);
    let (lon, lat, radius) = chunk.cone();
    let cone = Cone {
        ra: lon.to_degrees(),
        dec: lat.to_degrees(),
        radius: radius.to_degrees() + config.margin / 3600.0,
    };

    let mut discs: Vec<Exclusion> = Vec::new();
    for catalogue in &config.catalogues {
        let rows = reader.cone(catalogue, cone).with_context(|| {
            format!(
                "failed to read {} for chunk {index}",
                catalogue.name
            )
        })?;
        discs.extend(exclusions(
            &catalogue.params,
            &rows,
            epoch,
            config.fibre_radius,
        ));
    }

    let max_radius = discs.iter().map(|d| d.radius).fold(0.0, f64::max);
    Ok(Computed {
        mask: ChunkMask {
            chunk: index,
            mask: chunk.mask(&discs),
        },
        n_sources: discs.len(),
        max_radius,
    })
}

/// Path of the file written during the run, renamed to `output` when it finishes.
fn partial_path(output: &Path) -> PathBuf {
    let mut name = output.as_os_str().to_owned();
    name.push(".partial");
    PathBuf::from(name)
}

/// Runs the `mask` command.
pub fn run(config: &Config, options: &Options) -> anyhow::Result<()> {
    if options.output.exists() && !options.overwrite {
        bail!(
            "{} already exists; use --overwrite to replace it",
            options.output.display()
        );
    }
    let epoch = config.epoch.unwrap_or_else(current_julian_year);
    let chunks = chunk_list(config, options.chunks.as_deref())?;
    let names: Vec<&str> = config.catalogues.iter().map(|c| c.name.as_str()).collect();
    log::info!(
        "Computing the mask at order {} in {} chunks of order {}, with fibre radius {}\" \
         at epoch {epoch:.3}, from {}.",
        config.order,
        chunks.len(),
        config.chunk_order,
        config.fibre_radius,
        names.join(", ")
    );

    let readers = open_readers(config, options)?;
    let partial = partial_path(&options.output);
    let mut writer = MaskWriter::create(
        &partial,
        config.order,
        config.chunk_order,
        metadata(config, epoch, chunks.len())?,
    )?;

    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(options.workers)
        .build()?;
    let batch_size = (options.workers * 4).max(1);
    let warned = AtomicBool::new(false);
    let start = Instant::now();
    let mut last_log = Instant::now();
    let (mut done, mut n_valid, mut n_pixels) = (0usize, 0u64, 0u64);

    for batch in chunks.chunks(batch_size) {
        let computed = pool.install(|| {
            batch
                .par_iter()
                .map(|&index| compute_chunk(config, &readers, epoch, index))
                .collect::<anyhow::Result<Vec<Computed>>>()
        })?;

        for result in &computed {
            if result.max_radius > config.margin && !warned.swap(true, Ordering::Relaxed) {
                log::warn!(
                    "Chunk {} has a source with exclusion radius {:.1}\" larger than the \
                     margin ({}\"): sources outside the margin may be missed. Increase margin.",
                    result.mask.chunk,
                    result.max_radius,
                    config.margin
                );
            }
            log::debug!(
                "Chunk {}: {} sources, {} valid pixels.",
                result.mask.chunk,
                result.n_sources,
                result.mask.n_valid()
            );
            n_valid += result.mask.n_valid();
            n_pixels += result.mask.mask.len();
        }
        let masks: Vec<ChunkMask> = computed.into_iter().map(|c| c.mask).collect();
        writer.write(&masks)?;

        done += batch.len();
        if last_log.elapsed() >= PROGRESS_INTERVAL || done == chunks.len() {
            last_log = Instant::now();
            let elapsed = start.elapsed().as_secs_f64();
            let remaining = elapsed / done as f64 * (chunks.len() - done) as f64;
            log::info!(
                "{done}/{} chunks ({:.1}%), {:.1}% valid; {} elapsed, {} remaining.",
                chunks.len(),
                100.0 * done as f64 / chunks.len() as f64,
                100.0 * n_valid as f64 / n_pixels.max(1) as f64,
                format_duration(elapsed),
                format_duration(remaining)
            );
        }
    }

    writer.close()?;
    std::fs::rename(&partial, &options.output).with_context(|| {
        format!(
            "failed to rename {} to {}",
            partial.display(),
            options.output.display()
        )
    })?;
    log::info!("Mask written to {}.", options.output.display());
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
    use cdshealpix::nested;

    use super::*;
    use crate::output::tests::read_mask;
    use crate::sources::hats::tests::{TestSource, temp_dir, write_hats, write_parquet};

    fn options(output: PathBuf, chunks: Option<Vec<u64>>) -> Options {
        Options {
            output,
            workers: 2,
            chunks,
            overwrite: false,
            hats_cache_rows: 1000,
            connect_timeout: Duration::from_secs(1),
        }
    }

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

    /// Computes a small mask from a HATS and a Parquet catalogue and checks every pixel
    /// against a brute force calculation.
    #[test]
    fn end_to_end() {
        let dir = temp_dir("mask");
        // Bright and faint sources around (45, 30) deg, which is in chunk 1 at order 1.
        let sources: Vec<TestSource> = (0..300)
            .map(|i| {
                let ra = 44.0 + (i % 20) as f64 * 0.1 + (i % 7) as f64 * 0.003;
                let dec = 29.0 + (i / 20) as f64 * 0.13;
                let mag = match i % 5 {
                    0 => Some(8.0),
                    1 => None,
                    _ => Some(17.0),
                };
                (ra, dec, mag)
            })
            .collect();
        let (hats_sources, parquet_sources) = sources.split_at(150);
        write_hats(&dir.join("hats_cat"), hats_sources, 3, true);
        write_parquet(&dir.join("pq_cat.parquet"), parquet_sources);

        let chunk_order = 5;
        let order = 11;
        let text = format!(
            "order: {order}\nchunk_order: {chunk_order}\nfibre_radius: 30\nepoch: 2030\n\
             margin: 200\nsource:\n  type: hats\n  root: {root}\ncatalogues:\n  \
             hats_cat:\n    ra_column: ra\n    dec_column: dec\n    mag_column: mag\n    \
             mag_threshold: 10\n  pq_cat:\n    ra_column: ra\n    dec_column: dec\n    \
             mag_column: mag\n    mag_threshold: 10\n    parquet_path: {pq}\n",
            root = dir.display(),
            pq = dir.join("pq_cat.parquet").display()
        );
        let config = Config::parse(&text).unwrap();

        let centre = nested::hash(
            chunk_order,
            45.0_f64.to_radians(),
            30.0_f64.to_radians(),
        );
        let chunks = vec![centre, centre + 1, 3];
        let output = dir.join("mask.parquet");
        run(&config, &options(output.clone(), Some(chunks))).unwrap();
        assert!(!partial_path(&output).exists());

        let (metadata, orders, rows) = read_mask(&output);
        assert_eq!(orders, [(order, chunk_order); 3]);
        assert_eq!(metadata["order"], order);
        assert_eq!(metadata["fibre_radius"], 30.0);
        assert_eq!(metadata["complete"], false);
        assert_eq!(
            metadata["catalogues"].as_array().unwrap().len(),
            2
        );
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].0, 3);

        // Brute force: a pixel is valid if its centre is farther than the exclusion
        // radius of every source.
        let radius = |mag: Option<f32>| {
            match mag {
                Some(mag) if mag <= 10.0 => 5.0 + (10.0 - f64::from(mag)).powf(1.5) / 0.2,
                _ => 30.0_f64,
            }
            .max(30.0)
        };
        let n_pixels = 1u64 << (2 * (order - chunk_order));
        let mut total_valid = 0;
        for (chunk, n_valid, mask) in &rows {
            let mut count = 0;
            for bit in 0..n_pixels {
                let (lon, lat) = nested::center(
                    order,
                    (chunk << (2 * (order - chunk_order))) + bit,
                );
                let valid = sources.iter().all(|s| {
                    let distance =
                        cdshealpix::haversine_dist(lon, lat, s.0.to_radians(), s.1.to_radians())
                            .to_degrees()
                            * 3600.0;
                    distance > radius(s.2)
                });
                let stored = if mask.is_empty() {
                    *n_valid == n_pixels
                } else {
                    mask[(bit / 8) as usize] & (1 << (bit % 8)) != 0
                };
                assert_eq!(stored, valid, "chunk {chunk} pixel {bit}");
                count += u64::from(valid);
            }
            assert_eq!(count, *n_valid);
            total_valid += count;
        }
        // Chunk 3 is far away and fully valid; the others are partly masked.
        assert_eq!(rows[0], (3, n_pixels, vec![]));
        assert!(total_valid < 3 * n_pixels);

        // The output is not overwritten without --overwrite.
        let err = run(&config, &options(output.clone(), Some(vec![0]))).unwrap_err();
        assert!(err.to_string().contains("already exists"));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
