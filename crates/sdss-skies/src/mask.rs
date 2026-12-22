//! The `mask` command: computes an all-sky mask of the HEALPix pixels that are valid
//! skies.
//!
//! The sky is split in chunks, the HEALPix cells at `chunk_order`, which are computed in
//! parallel. For each chunk, the sources of every catalogue in a cone that contains the
//! chunk and a margin around it are read, their positions propagated to the epoch of the
//! mask, and the pixels each source excludes, following the pixel rule, are marked as not
//! valid skies (see [`crate::catalogue`] and [`crate::config::PixelRule`]). The chunks are written in order
//! to a Parquet file (see [`crate::output`]).

use crate::catalogue::Exclusion;
use crate::chunk::Chunk;
use crate::config::Config;
use crate::output::{ChunkMask, MaskWriter};
use crate::runner::{self, Options};
use crate::sources::SourceReader;

/// The metadata stored in the mask file.
fn metadata(config: &Config, epoch: f64, n_chunks: usize) -> anyhow::Result<String> {
    let value = serde_json::json!({
        "version": env!("CARGO_PKG_VERSION"),
        "order": config.order,
        "chunk_order": config.chunk_order,
        "pixel_rule": config.pixel_rule,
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
    let discs: Vec<Exclusion> = runner::read_sources(config, reader, epoch, &chunk)?
        .into_iter()
        .flatten()
        .collect();
    Ok(Computed {
        mask: ChunkMask {
            chunk: index,
            mask: chunk.mask(&discs, config.pixel_rule),
        },
        n_sources: discs.len(),
        max_radius: runner::max_radius(&discs),
    })
}

/// Runs the `mask` command.
pub fn run(config: &Config, options: &Options) -> anyhow::Result<()> {
    runner::check_output(options)?;
    let epoch = config.epoch.unwrap_or_else(runner::current_julian_year);
    let chunks = runner::chunk_list(config, options.chunks.as_deref())?;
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

    let readers = runner::open_readers(config, options)?;
    let partial = runner::partial_path(&options.output);
    let mut writer = MaskWriter::create(
        &partial,
        config.order,
        config.chunk_order,
        config.row_group_size,
        metadata(config, epoch, chunks.len())?,
    )?;

    let mut warned = false;
    let (mut n_valid, mut n_pixels) = (0u64, 0u64);
    runner::process_chunks(
        &chunks,
        options.workers,
        |index| compute_chunk(config, &readers, epoch, index),
        |computed| {
            for result in &computed {
                runner::warn_margin(
                    &mut warned,
                    result.mask.chunk,
                    result.max_radius,
                    config.margin,
                );
                log::debug!(
                    "Chunk {}: {} sources, {} valid pixels.",
                    result.mask.chunk,
                    result.n_sources,
                    result.mask.n_valid()
                );
                n_valid += result.mask.n_valid();
                n_pixels += result.mask.mask.len();
            }
            writer.write(computed.into_iter().map(|c| c.mask).collect())?;
            Ok(format!(
                ", {:.1}% valid",
                100.0 * n_valid as f64 / n_pixels.max(1) as f64
            ))
        },
    )?;

    writer.close()?;
    runner::finish(&partial, &options.output)?;
    log::info!("Mask written to {}.", options.output.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::Duration;

    use cdshealpix::nested;
    use sdss_skies::SkyMask;

    use super::*;
    use crate::output::tests::read_mask;
    use crate::runner::partial_path;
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
             pixel_rule: centre\n\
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
        assert_eq!(metadata["pixel_rule"], "centre");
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
        let mut sky_mask = SkyMask::open(&output).unwrap();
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
                assert_eq!(
                    sky_mask
                        .is_valid(lon.to_degrees(), lat.to_degrees())
                        .unwrap(),
                    Some(valid),
                    "chunk {chunk} pixel {bit}"
                );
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
