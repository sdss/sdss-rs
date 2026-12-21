//! The `create-catalogue` command: creates a catalogue of sky positions, a sample of the
//! valid skies of each catalogue, as `create_sky_catalogue` in `target_selection`.
//!
//! The sky is processed in chunks, the HEALPix cells at `chunk_order`, in parallel, as in
//! the mask. The sky candidates are the pixels of each chunk at `order`, at their centres.
//! For each catalogue, the sources in a cone that contains the chunk and a margin around
//! it are read, their positions propagated to the epoch of the catalogue, and a candidate
//! is valid if it is not excluded by any source, following the pixel rule, as in the mask
//! (see [`crate::catalogue`] and [`crate::config::PixelRule`]). The distance to the nearest source (`sep_neighbour`) is computed
//! for the candidates that are considered for selection and for those in the output.
//!
//! The chunk is split in sampling pixels, the HEALPix cells at `sampling.order`, and in
//! each of them `n_skies / 4^(sampling.order - chunk_order)` skies are selected for each
//! catalogue:
//!
//! 1. If there is a reference catalogue, and this is not it, the skies selected for the
//!    reference that are valid both in it and in this catalogue.
//! 2. Up to the quota, a random sample, without replacement, of the other valid candidates,
//!    with probabilities proportional to `sep_neighbour` (capped at the margin, which is
//!    also the weight of candidates with no source within the margin).
//! 3. If there are not enough valid candidates, the invalid ones farthest from their
//!    nearest source.
//!
//! The reference catalogue, if any, is processed first. The output has a row for each sky
//! selected for any catalogue, with the columns of every catalogue (see
//! [`crate::sky_output`]). The random sample is reproducible: each chunk and catalogue has
//! its own random stream derived from the seed.

use std::ops::Range;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Context;
use cdshealpix::nested;
use sdss_knn::SkyTree;

use crate::catalogue::Exclusion;
use crate::chunk::{ARCSEC_PER_RAD, Bitmap, Chunk};
use crate::config::{Config, PixelRule, Sampling};
use crate::runner::{self, Options};
use crate::sky_output::SkyWriter;
use crate::sources::SourceReader;

/// The nearest source to a sky candidate.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Neighbour {
    /// Distance in arcsec, if a source is within the margin.
    pub sep: Option<f32>,
    /// Magnitude of the nearest source, if it is within the margin and has one.
    pub mag: Option<f32>,
}

/// What a catalogue says about a sky.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SkyFlags {
    /// The sky is not within the exclusion radius of any source of the catalogue.
    pub valid: bool,
    /// The sky was selected for the catalogue.
    pub selected: bool,
    pub neighbour: Neighbour,
}

/// A sky in the output.
#[derive(Debug, Clone, PartialEq)]
pub struct Sky {
    /// NESTED index of the pixel at `order`.
    pub pix: u64,
    /// Coordinates of the pixel centre, in degrees.
    pub ra: f64,
    pub dec: f64,
    /// NESTED index of the sampling pixel at `sampling.order`.
    pub down_pix: u64,
    /// One for each catalogue, in the order of the configuration.
    pub flags: Vec<SkyFlags>,
}

/// The skies of a chunk.
#[derive(Debug, Clone, PartialEq)]
pub struct ChunkSkies {
    pub chunk: u64,
    pub skies: Vec<Sky>,
    n_sources: usize,
    /// Largest exclusion radius of the sources, in arcsec.
    max_radius: f64,
}

/// A small random number generator (SplitMix64), so that the sample only depends on the
/// seed.
#[derive(Debug, Clone)]
struct Rng(u64);

impl Rng {
    /// The random stream of a catalogue in a chunk.
    fn stream(seed: u64, chunk: u64, catalogue: usize) -> Self {
        let chunk_seed = Self(seed).next_u64() ^ chunk;
        let catalogue_seed = Self(chunk_seed).next_u64() ^ catalogue as u64;
        Self(Self(catalogue_seed).next_u64())
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// A uniform number in (0, 1].
    fn uniform(&mut self) -> f64 {
        ((self.next_u64() >> 11) + 1) as f64 / (1u64 << 53) as f64
    }
}

/// A seed for runs without one.
fn random_seed() -> u64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos() as u64);
    Rng(nanos ^ u64::from(std::process::id())).next_u64()
}

/// A catalogue in a chunk: its sources, and which candidates are valid.
struct CatalogueChunk {
    discs: Vec<Exclusion>,
    tree: Option<SkyTree>,
    valid: Bitmap,
}

impl CatalogueChunk {
    fn new(chunk: &Chunk, discs: Vec<Exclusion>, rule: PixelRule) -> anyhow::Result<Self> {
        let valid = chunk.mask(&discs, rule);
        let coords: Vec<(f64, f64)> = discs.iter().map(|d| (d.lon, d.lat)).collect();
        let tree = if coords.is_empty() {
            None
        } else {
            Some(SkyTree::new(&coords)?)
        };
        Ok(Self { discs, tree, valid })
    }

    /// The nearest source to the centre of the candidate at `offset` in the chunk, if it
    /// is within `margin` arcsec. The sources of the chunk are complete within the margin.
    fn neighbour(&self, chunk: &Chunk, offset: u64, margin: f64) -> anyhow::Result<Neighbour> {
        let Some(tree) = &self.tree else {
            return Ok(Neighbour::default());
        };
        let centre = nested::center(chunk.order, chunk.first_pixel() + offset);
        Ok(match tree.nearest(&centre, 1)?.first() {
            Some(&(distance, index)) if distance * ARCSEC_PER_RAD <= margin => {
                let mag = self.discs[index].mag;
                Neighbour {
                    sep: Some((distance * ARCSEC_PER_RAD) as f32),
                    mag: mag.is_finite().then_some(mag as f32),
                }
            }
            _ => Neighbour::default(),
        })
    }

    /// The weight of a candidate in the random sample and to rank the invalid ones: the
    /// distance to its nearest source, or `margin` if there is none within it.
    fn weight(&self, chunk: &Chunk, offset: u64, margin: f64) -> anyhow::Result<f64> {
        let sep = self.neighbour(chunk, offset, margin)?.sep;
        Ok(sep.map_or(margin, f64::from).min(margin))
    }

    /// Selects the skies of the sampling pixel `range` (offsets in the chunk), starting
    /// with `picked`, which must be valid and sorted.
    fn select(
        &self,
        chunk: &Chunk,
        range: Range<u64>,
        mut picked: Vec<u64>,
        quota: usize,
        margin: f64,
        rng: &mut Rng,
    ) -> anyhow::Result<Vec<u64>> {
        let mut need = quota.saturating_sub(picked.len());
        if need > 0 {
            let candidates: Vec<u64> = range
                .clone()
                .filter(|&offset| self.valid.get(offset) && picked.binary_search(&offset).is_err())
                .collect();
            if candidates.len() <= need {
                need -= candidates.len();
                picked.extend(candidates);
            } else {
                // Weighted sample without replacement (Efraimidis and Spirakis): the
                // largest keys ln(u) / w.
                let mut keyed = candidates
                    .into_iter()
                    .map(|offset| {
                        let weight = self.weight(chunk, offset, margin)?;
                        let key = if weight > 0.0 {
                            rng.uniform().ln() / weight
                        } else {
                            f64::NEG_INFINITY
                        };
                        Ok((key, offset))
                    })
                    .collect::<anyhow::Result<Vec<(f64, u64)>>>()?;
                keyed.select_nth_unstable_by(need - 1, |a, b| {
                    b.0.total_cmp(&a.0).then(a.1.cmp(&b.1))
                });
                picked.extend(keyed[..need].iter().map(|&(_, offset)| offset));
                need = 0;
            }
        }
        if need > 0 {
            // Not enough valid candidates: the invalid ones farthest from a source.
            let mut ranked = range
                .filter(|&offset| !self.valid.get(offset))
                .map(|offset| Ok((self.weight(chunk, offset, margin)?, offset)))
                .collect::<anyhow::Result<Vec<(f64, u64)>>>()?;
            ranked.sort_unstable_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
            picked.extend(ranked.iter().take(need).map(|&(_, offset)| offset));
        }
        picked.sort_unstable();
        Ok(picked)
    }
}

/// Selects the skies of a chunk, given the exclusion discs of each catalogue.
fn select_chunk(
    config: &Config,
    sampling: &Sampling,
    seed: u64,
    chunk: &Chunk,
    discs: Vec<Vec<Exclusion>>,
) -> anyhow::Result<Vec<Sky>> {
    let catalogues = discs
        .into_iter()
        .map(|discs| CatalogueChunk::new(chunk, discs, config.pixel_rule))
        .collect::<anyhow::Result<Vec<_>>>()?;
    let reference = sampling
        .reference
        .as_ref()
        .and_then(|name| config.catalogues.iter().position(|c| &c.name == name));
    // The reference first.
    let mut order: Vec<usize> = (0..catalogues.len()).collect();
    if let Some(reference) = reference {
        order.retain(|&i| i != reference);
        order.insert(0, reference);
    }

    let mut rngs: Vec<Rng> = (0..catalogues.len())
        .map(|i| Rng::stream(seed, chunk.index, i))
        .collect();
    let quota = sampling.per_pixel(chunk.chunk_order) as usize;
    let down_shift = 2 * u32::from(chunk.order - sampling.order);
    let down_size = 1u64 << down_shift;
    let n_down = chunk.n_pixels() / down_size;

    let mut skies = Vec::new();
    for down in 0..n_down {
        let range = down * down_size..(down + 1) * down_size;
        let mut selected: Vec<Vec<u64>> = vec![Vec::new(); catalogues.len()];
        for &i in &order {
            let catalogue = &catalogues[i];
            let picked = match reference {
                Some(reference) if reference != i => selected[reference]
                    .iter()
                    .copied()
                    .filter(|&offset| {
                        catalogues[reference].valid.get(offset) && catalogue.valid.get(offset)
                    })
                    .collect(),
                _ => Vec::new(),
            };
            selected[i] = catalogue.select(
                chunk,
                range.clone(),
                picked,
                quota,
                config.margin,
                &mut rngs[i],
            )?;
        }

        let mut offsets: Vec<u64> = selected.iter().flatten().copied().collect();
        offsets.sort_unstable();
        offsets.dedup();
        for offset in offsets {
            let pix = chunk.first_pixel() + offset;
            let (lon, lat) = nested::center(chunk.order, pix);
            let flags = catalogues
                .iter()
                .zip(&selected)
                .map(|(catalogue, selected)| {
                    Ok(SkyFlags {
                        valid: catalogue.valid.get(offset),
                        selected: selected.binary_search(&offset).is_ok(),
                        neighbour: catalogue.neighbour(chunk, offset, config.margin)?,
                    })
                })
                .collect::<anyhow::Result<Vec<_>>>()?;
            skies.push(Sky {
                pix,
                ra: lon.to_degrees(),
                dec: lat.to_degrees(),
                down_pix: pix >> down_shift,
                flags,
            });
        }
    }
    Ok(skies)
}

/// Computes the skies of a chunk.
fn compute_chunk(
    config: &Config,
    sampling: &Sampling,
    reader: &impl SourceReader,
    epoch: f64,
    seed: u64,
    index: u64,
) -> anyhow::Result<ChunkSkies> {
    let chunk = Chunk::new(index, config.chunk_order, config.order);
    let discs = runner::read_sources(config, reader, epoch, &chunk)?;
    let n_sources = discs.iter().map(Vec::len).sum();
    let max_radius = runner::max_radius(discs.iter().flatten());
    let skies = select_chunk(config, sampling, seed, &chunk, discs)
        .with_context(|| format!("failed to select the skies of chunk {index}"))?;
    Ok(ChunkSkies {
        chunk: index,
        skies,
        n_sources,
        max_radius,
    })
}

/// The metadata stored in the sky catalogue file.
fn metadata(
    config: &Config,
    sampling: &Sampling,
    epoch: f64,
    seed: u64,
    n_chunks: usize,
) -> anyhow::Result<String> {
    let value = serde_json::json!({
        "version": env!("CARGO_PKG_VERSION"),
        "command": "create-catalogue",
        "order": config.order,
        "chunk_order": config.chunk_order,
        "sampling": {
            "order": sampling.order,
            "n_skies": sampling.n_skies,
            "per_pixel": sampling.per_pixel(config.chunk_order),
            "reference": sampling.reference,
            "seed": seed,
        },
        "pixel_rule": config.pixel_rule,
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

/// Runs the `create-catalogue` command.
pub fn run(config: &Config, options: &Options) -> anyhow::Result<()> {
    let sampling = config
        .sampling
        .as_ref()
        .context("the configuration has no sampling parameters")?;
    runner::check_output(options)?;
    let epoch = config.epoch.unwrap_or_else(runner::current_julian_year);
    let seed = sampling.seed.unwrap_or_else(random_seed);
    let chunks = runner::chunk_list(config, options.chunks.as_deref())?;
    let names: Vec<&str> = config.catalogues.iter().map(|c| c.name.as_str()).collect();
    log::info!(
        "Creating the sky catalogue at order {} in {} chunks of order {}, selecting {} \
         skies per pixel of order {} and catalogue, with fibre radius {}\" at epoch \
         {epoch:.3} and seed {seed}, from {}.",
        config.order,
        chunks.len(),
        config.chunk_order,
        sampling.per_pixel(config.chunk_order),
        sampling.order,
        config.fibre_radius,
        names.join(", ")
    );
    if let Some(reference) = &sampling.reference {
        log::info!("The skies selected for {reference} are reused by the other catalogues.");
    }

    let readers = runner::open_readers(config, options)?;
    let partial = runner::partial_path(&options.output);
    let mut writer = SkyWriter::create(
        &partial,
        config,
        metadata(config, sampling, epoch, seed, chunks.len())?,
    )?;

    let mut warned = false;
    let mut n_skies = 0usize;
    runner::process_chunks(
        &chunks,
        options.workers,
        |index| compute_chunk(config, sampling, &readers, epoch, seed, index),
        |computed| {
            for result in &computed {
                runner::warn_margin(
                    &mut warned,
                    result.chunk,
                    result.max_radius,
                    config.margin,
                );
                log::debug!(
                    "Chunk {}: {} sources, {} skies.",
                    result.chunk,
                    result.n_sources,
                    result.skies.len()
                );
                n_skies += result.skies.len();
            }
            writer.write(computed)?;
            Ok(format!(", {n_skies} skies"))
        },
    )?;

    writer.close()?;
    runner::finish(&partial, &options.output)?;
    log::info!(
        "Sky catalogue with {n_skies} skies written to {}.",
        options.output.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::Duration;

    use super::*;
    use crate::config::Kind;
    use crate::sky_output::tests::read_skies;
    use crate::sources::hats::tests::{TestSource, temp_dir, write_hats, write_parquet};

    /// A configuration for a small catalogue: candidates at order 11 in chunks of order 5,
    /// sampled in pixels of order 6 (4 per chunk), 8 skies per chunk (2 per pixel).
    fn small_config(catalogues: &str, sampling: &str) -> Config {
        let text = format!(
            "order: 11\nchunk_order: 5\nfibre_radius: 30\nepoch: 2030\nmargin: 200\n\
             source:\n  type: hats\n  root: /x\nsampling:\n  order: 6\n  n_skies: 8\n\
             {sampling}catalogues:\n{catalogues}"
        );
        Config::parse_kind(&text, Kind::Catalogue).unwrap()
    }

    fn disc(lon: f64, lat: f64, radius: f64) -> Exclusion {
        Exclusion {
            lon,
            lat,
            radius,
            bright: true,
            mag: 12.0,
        }
    }

    #[test]
    fn rng_streams() {
        let mut a = Rng::stream(1, 10, 0);
        let mut b = Rng::stream(1, 10, 0);
        let mut c = Rng::stream(1, 11, 0);
        let mut d = Rng::stream(1, 10, 1);
        let (va, vb, vc, vd) = (
            a.next_u64(),
            b.next_u64(),
            c.next_u64(),
            d.next_u64(),
        );
        assert_eq!(va, vb);
        assert_ne!(va, vc);
        assert_ne!(va, vd);
        for _ in 0..1000 {
            let u = a.uniform();
            assert!(u > 0.0 && u <= 1.0);
        }
    }

    /// Selection in a single chunk with a reference catalogue, checked against the rules.
    #[test]
    fn selection_rules() {
        let config = small_config(
            "  reference:\n    ra_column: ra\n    dec_column: dec\n  \
             other:\n    ra_column: ra\n    dec_column: dec\n",
            "  reference: reference\n  seed: 7\n",
        );
        let sampling = config.sampling.as_ref().unwrap();
        let chunk = Chunk::new(100, 5, 11);
        let (lon, lat) = nested::center(5, 100);
        // The reference has a few sources; the other many, so that one sampling pixel has
        // no valid candidates and needs invalid ones.
        let reference: Vec<Exclusion> = (0..10)
            .map(|i| disc(lon + i as f64 * 0.002, lat, 40.0))
            .collect();
        let first_down = Chunk::new(100 * 4, 6, 11);
        let mut other: Vec<Exclusion> = (0..first_down.n_pixels())
            .map(|bit| {
                let (plon, plat) = nested::center(11, first_down.first_pixel() + bit);
                disc(plon, plat, 40.0)
            })
            .collect();
        other.push(disc(lon, lat + 0.003, 100.0));

        let skies = select_chunk(
            &config,
            sampling,
            7,
            &chunk,
            vec![reference.clone(), other.clone()],
        )
        .unwrap();
        let again = select_chunk(
            &config,
            sampling,
            7,
            &chunk,
            vec![reference, other],
        )
        .unwrap();
        assert_eq!(
            skies, again,
            "the selection depends only on the seed"
        );

        let mut per_down: std::collections::BTreeMap<u64, [usize; 2]> = Default::default();
        for sky in &skies {
            assert_eq!(
                sky.pix >> (2 * (11 - 5)),
                100,
                "sky outside the chunk"
            );
            assert_eq!(sky.down_pix, sky.pix >> (2 * (11 - 6)));
            let counts = per_down.entry(sky.down_pix).or_default();
            for (i, flags) in sky.flags.iter().enumerate() {
                counts[i] += usize::from(flags.selected);
                if let Some(sep) = flags.neighbour.sep {
                    assert!(f64::from(sep) <= 200.0);
                }
            }
            // A sky selected for the reference and valid in both is also selected for
            // the other catalogue.
            let [r, o] = [sky.flags[0], sky.flags[1]];
            if r.selected && r.valid && o.valid {
                assert!(o.selected);
            }
            // Selected skies are valid unless the sampling pixel had too few.
            if r.selected {
                assert!(r.valid);
            }
        }
        assert_eq!(per_down.len(), 4);
        for counts in per_down.values() {
            assert_eq!(*counts, [2, 2]);
        }
        // The first sampling pixel has no valid candidates for the other catalogue, so its
        // skies are invalid ones.
        let first: Vec<&Sky> = skies
            .iter()
            .filter(|s| s.down_pix == 400 && s.flags[1].selected)
            .collect();
        assert_eq!(first.len(), 2);
        assert!(first.iter().all(|s| !s.flags[1].valid));
    }

    /// Candidates far from any source are preferred.
    #[test]
    fn weighted_sample_prefers_isolated_candidates() {
        let config = small_config(
            "  cat:\n    ra_column: ra\n    dec_column: dec\n",
            "",
        );
        assert!(config.sampling.is_some());
        let chunk = Chunk::new(100, 5, 11);
        // Sources on a grid over half of every sampling pixel, so that many candidates are
        // valid but close to a source.
        let mut discs = Vec::new();
        for bit in 0..chunk.n_pixels() {
            if bit % 256 < 128 && bit % 3 == 0 {
                let (plon, plat) = nested::center(11, chunk.first_pixel() + bit);
                discs.push(disc(plon + 1e-5, plat, 30.0));
            }
        }
        let catalogue = CatalogueChunk::new(&chunk, discs, PixelRule::Centre).unwrap();
        let (mut near, mut far) = (0, 0);
        for seed in 0..50 {
            let mut rng = Rng::stream(seed, 0, 0);
            let picked = catalogue
                .select(&chunk, 0..256, Vec::new(), 4, 200.0, &mut rng)
                .unwrap();
            assert_eq!(picked.len(), 4);
            for offset in picked {
                assert!(catalogue.valid.get(offset));
                let sep = catalogue.neighbour(&chunk, offset, 200.0).unwrap().sep;
                if sep.is_some_and(|sep| sep < 60.0) {
                    near += 1;
                } else {
                    far += 1;
                }
            }
        }
        assert!(far > 2 * near, "far {far}, near {near}");
    }

    /// Creates a small catalogue from a HATS and a Parquet catalogue.
    #[test]
    fn end_to_end() {
        let dir = temp_dir("sky_catalogue");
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

        let text = format!(
            "order: 11\nchunk_order: 5\nfibre_radius: 30\nepoch: 2030\nmargin: 200\n\
             row_group_size: 2\n\
             sampling:\n  order: 6\n  n_skies: 8\n  reference: hats_cat\n  seed: 1\n\
             source:\n  type: hats\n  root: {root}\ncatalogues:\n  \
             hats_cat:\n    alias: hc\n    ra_column: ra\n    dec_column: dec\n    \
             mag_column: mag\n    mag_threshold: 10\n  pq_cat:\n    ra_column: ra\n    \
             dec_column: dec\n    parquet_path: {pq}\n",
            root = dir.display(),
            pq = dir.join("pq_cat.parquet").display()
        );
        let config = Config::parse_kind(&text, Kind::Catalogue).unwrap();
        let centre = nested::hash(5, 45.0_f64.to_radians(), 30.0_f64.to_radians());
        let output = dir.join("skies.parquet");
        let options = |output: PathBuf| Options {
            output,
            workers: 2,
            chunks: Some(vec![centre, 3, centre + 1]),
            overwrite: false,
            hats_cache_rows: 1000,
            connect_timeout: Duration::from_secs(1),
        };
        run(&config, &options(output.clone())).unwrap();
        assert!(!runner::partial_path(&output).exists());

        let (metadata, columns, rows) = read_skies(&output);
        // Three chunks in row groups of two.
        let reader =
            parquet::file::reader::SerializedFileReader::new(std::fs::File::open(&output).unwrap())
                .unwrap();
        assert_eq!(
            parquet::file::reader::FileReader::metadata(&reader).num_row_groups(),
            2
        );
        assert_eq!(metadata["command"], "create-catalogue");
        assert_eq!(metadata["sampling"]["seed"], 1);
        assert_eq!(metadata["sampling"]["per_pixel"], 2);
        assert_eq!(metadata["complete"], false);
        assert_eq!(
            columns,
            [
                "pix_2048",
                "ra",
                "dec",
                "tile_32",
                "down_pix",
                "valid_hc",
                "selected_hc",
                "sep_neighbour_hc",
                "mag_neighbour_hc",
                "valid_pq_cat",
                "selected_pq_cat",
                "sep_neighbour_pq_cat",
            ]
        );
        // Each chunk has 4 sampling pixels with 2 skies per catalogue.
        let tiles: Vec<i64> = rows.iter().map(|r| r.tile).collect();
        assert!(tiles.is_sorted());
        for tile in [3, centre as i64, centre as i64 + 1] {
            let in_tile: Vec<_> = rows.iter().filter(|r| r.tile == tile).collect();
            assert_eq!(
                in_tile.iter().filter(|r| r.selected[0]).count(),
                8,
                "tile {tile}"
            );
            assert_eq!(
                in_tile.iter().filter(|r| r.selected[1]).count(),
                8
            );
        }
        // Chunk 3 is far from the sources: all valid, no neighbours.
        let far: Vec<_> = rows.iter().filter(|r| r.tile == 3).collect();
        assert_eq!(far.len(), 8);
        assert!(
            far.iter()
                .all(|r| r.valid == [true, true] && r.sep == [None, None])
        );
        // Near the sources, some skies have neighbours within the margin.
        assert!(rows.iter().any(|r| r.sep[0].is_some()));
        // The centre of each pixel.
        for row in &rows {
            let (lon, lat) = nested::center(11, row.pix as u64);
            assert!((row.ra - lon.to_degrees()).abs() < 1e-12);
            assert!((row.dec - lat.to_degrees()).abs() < 1e-12);
        }

        // The same seed gives the same catalogue.
        let output2 = dir.join("skies2.parquet");
        run(&config, &options(output2.clone())).unwrap();
        assert_eq!(read_skies(&output2).2, rows);

        let err = run(&config, &options(output)).unwrap_err();
        assert!(err.to_string().contains("already exists"));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
