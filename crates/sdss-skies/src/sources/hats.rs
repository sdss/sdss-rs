//! Catalogue sources from HATS collections, as written by `hats-rs`.
//!
//! A collection is either a directory with a `collection.properties` file and the object
//! catalogue in `object/`, or the object catalogue itself (a directory with a
//! `properties` file). The partitions are listed in `partition_info.csv` or, if it does
//! not exist, found in `dataset/Norder=<order>/Dir=<dir>/Npix=<npix>`, which is either a
//! Parquet file (with or without the `.parquet` extension) or a directory of Parquet
//! files.
//!
//! The partitions that overlap a cone are read whole (only the columns needed) and kept
//! in a cache shared by the workers, so that neighbouring chunks do not read them again.
//! The margin catalogues are not used: the partitions next to a chunk are read instead.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context, bail};
use cdshealpix::nested;

use super::parquet::read_columns;
use super::{Cone, SourceReader, distance_deg};
use crate::catalogue::Rows;
use crate::config::{Catalogue, Location};

/// Default maximum number of rows kept in the cache of partitions.
pub const DEFAULT_CACHE_ROWS: usize = 50_000_000;

/// The partitions of a HATS catalogue.
#[derive(Debug, Clone, PartialEq)]
struct Partitions {
    /// The object catalogue directory (with `dataset/`).
    dir: PathBuf,
    /// NESTED indices of the partitions at each order.
    pixels: BTreeMap<u8, HashSet<u64>>,
}

impl Partitions {
    fn open(path: &Path) -> anyhow::Result<Self> {
        let dir = if path.join("collection.properties").is_file() {
            path.join("object")
        } else {
            path.to_owned()
        };
        if !dir.join("properties").is_file() && !dir.join("dataset").is_dir() {
            bail!(
                "{} is not a HATS collection or catalogue",
                path.display()
            );
        }

        let csv = dir.join("partition_info.csv");
        let list = if csv.is_file() {
            read_partition_info(&csv)?
        } else {
            scan_dataset(&dir.join("dataset"))?
        };
        if list.is_empty() {
            bail!("no partitions found in {}", dir.display());
        }

        let mut pixels: BTreeMap<u8, HashSet<u64>> = BTreeMap::new();
        for (order, npix) in list {
            if order > cdshealpix::DEPTH_MAX || npix >= nested::n_hash(order) {
                bail!(
                    "invalid partition Norder={order}/Npix={npix} in {}",
                    dir.display()
                );
            }
            pixels.entry(order).or_default().insert(npix);
        }
        Ok(Self { dir, pixels })
    }

    fn len(&self) -> usize {
        self.pixels.values().map(HashSet::len).sum()
    }

    /// The partitions that overlap a cone, as `(order, npix)`.
    fn overlapping(&self, cone: Cone) -> Vec<(u8, u64)> {
        let (lon, lat) = (cone.ra.to_radians(), cone.dec.to_radians());
        let radius = cone.radius.to_radians();
        let mut out = Vec::new();
        for (&order, pixels) in &self.pixels {
            let coverage = nested::cone_coverage_approx(order, lon, lat, radius);
            out.extend(
                coverage
                    .flat_iter()
                    .filter(|npix| pixels.contains(npix))
                    .map(|npix| (order, npix)),
            );
        }
        out
    }

    /// The Parquet files of a partition.
    fn files(&self, order: u8, npix: u64) -> anyhow::Result<Vec<PathBuf>> {
        let base = self
            .dir
            .join("dataset")
            .join(format!("Norder={order}"))
            .join(format!("Dir={}", npix / 10_000 * 10_000));
        let path = base.join(format!("Npix={npix}"));
        if path.is_dir() {
            let mut files = Vec::new();
            for entry in std::fs::read_dir(&path)
                .with_context(|| format!("failed to list {}", path.display()))?
            {
                let file = entry?.path();
                if file.extension().is_some_and(|ext| ext == "parquet") {
                    files.push(file);
                }
            }
            files.sort();
            return Ok(files);
        }
        let with_ext = base.join(format!("Npix={npix}.parquet"));
        for file in [with_ext, path] {
            if file.is_file() {
                return Ok(vec![file]);
            }
        }
        bail!(
            "partition Norder={order}/Npix={npix} not found in {}",
            self.dir.display()
        )
    }
}

/// Reads the `(Norder, Npix)` pairs in `partition_info.csv`.
fn read_partition_info(path: &Path) -> anyhow::Result<Vec<(u8, u64)>> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("failed to read {}", path.display()))?;
    let mut lines = text.lines().filter(|line| !line.trim().is_empty());
    let header: Vec<&str> = lines
        .next()
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .collect();
    let find = |name: &str| {
        header
            .iter()
            .position(|column| *column == name)
            .with_context(|| format!("no {name} column in {}", path.display()))
    };
    let (i_order, i_npix) = (find("Norder")?, find("Npix")?);

    lines
        .map(|line| {
            let fields: Vec<&str> = line.split(',').map(str::trim).collect();
            let parse = || -> Option<(u8, u64)> {
                Some((
                    fields.get(i_order)?.parse().ok()?,
                    fields.get(i_npix)?.parse().ok()?,
                ))
            };
            parse().with_context(|| format!("invalid line {line:?} in {}", path.display()))
        })
        .collect()
}

/// Finds the partitions in a HATS dataset directory.
fn scan_dataset(dataset: &Path) -> anyhow::Result<Vec<(u8, u64)>> {
    fn entries(dir: &Path, prefix: &str) -> anyhow::Result<Vec<(String, PathBuf)>> {
        let mut out = Vec::new();
        for entry in
            std::fs::read_dir(dir).with_context(|| format!("failed to list {}", dir.display()))?
        {
            let path = entry?.path();
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            if let Some(value) = name.strip_prefix(prefix) {
                let value = value.strip_suffix(".parquet").unwrap_or(value).to_owned();
                out.push((value, path));
            }
        }
        Ok(out)
    }

    let mut out = Vec::new();
    for (order, order_dir) in entries(dataset, "Norder=")? {
        let Ok(order) = order.parse::<u8>() else {
            continue;
        };
        for (_, dir) in entries(&order_dir, "Dir=")? {
            for (npix, _) in entries(&dir, "Npix=")? {
                if let Ok(npix) = npix.parse::<u64>() {
                    out.push((order, npix));
                }
            }
        }
    }
    Ok(out)
}

/// Partitions kept in memory, evicted least recently used first.
struct Cache {
    max_rows: usize,
    rows: usize,
    clock: u64,
    entries: HashMap<(String, u8, u64), (Arc<Rows>, u64)>,
}

impl Cache {
    fn get(&mut self, key: &(String, u8, u64)) -> Option<Arc<Rows>> {
        self.clock += 1;
        let clock = self.clock;
        self.entries.get_mut(key).map(|(rows, used)| {
            *used = clock;
            rows.clone()
        })
    }

    fn insert(&mut self, key: (String, u8, u64), rows: Arc<Rows>) {
        if rows.len() > self.max_rows || self.entries.contains_key(&key) {
            return;
        }
        while self.rows + rows.len() > self.max_rows {
            let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, (_, used))| *used)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            if let Some((evicted, _)) = self.entries.remove(&oldest) {
                self.rows -= evicted.len();
            }
        }
        self.clock += 1;
        self.rows += rows.len();
        self.entries.insert(key, (rows, self.clock));
    }
}

/// Reads catalogues from HATS collections.
pub struct HatsReader {
    partitions: HashMap<String, Partitions>,
    cache: Mutex<Cache>,
}

impl HatsReader {
    /// Opens the collections of the catalogues read from HATS; the others are ignored.
    pub fn new(catalogues: &[Catalogue], cache_rows: usize) -> anyhow::Result<Self> {
        let mut partitions = HashMap::new();
        for catalogue in catalogues {
            let Location::Hats(path) = &catalogue.location else {
                continue;
            };
            let parts = Partitions::open(path).with_context(|| {
                format!(
                    "failed to open the HATS collection of {}",
                    catalogue.name
                )
            })?;
            log::debug!(
                "{}: {} partitions in {}.",
                catalogue.name,
                parts.len(),
                parts.dir.display()
            );
            partitions.insert(catalogue.name.clone(), parts);
        }
        Ok(Self {
            partitions,
            cache: Mutex::new(Cache {
                max_rows: cache_rows,
                rows: 0,
                clock: 0,
                entries: HashMap::new(),
            }),
        })
    }

    /// The rows of a partition, from the cache or read from disk.
    fn partition(
        &self,
        catalogue: &Catalogue,
        parts: &Partitions,
        order: u8,
        npix: u64,
    ) -> anyhow::Result<Arc<Rows>> {
        let key = (catalogue.name.clone(), order, npix);
        if let Some(rows) = self.cache.lock().unwrap().get(&key) {
            return Ok(rows);
        }

        let names = Rows::columns(&catalogue.params);
        let mut rows: Option<Rows> = None;
        for file in parts.files(order, npix)? {
            let columns = read_columns(&file, &names)?;
            let file_rows = Rows::from_columns(&catalogue.params, columns);
            match &mut rows {
                Some(rows) => rows.extend(file_rows),
                None => rows = Some(file_rows),
            }
        }
        let rows = Arc::new(rows.unwrap_or_else(|| {
            Rows::from_columns(&catalogue.params, vec![Vec::new(); names.len()])
        }));
        self.cache.lock().unwrap().insert(key, rows.clone());
        Ok(rows)
    }
}

impl SourceReader for HatsReader {
    fn cone(&self, catalogue: &Catalogue, cone: Cone) -> anyhow::Result<Rows> {
        let parts = self
            .partitions
            .get(&catalogue.name)
            .with_context(|| format!("no HATS collection for {}", catalogue.name))?;
        let n_columns = Rows::columns(&catalogue.params).len();
        let mut out = Rows::from_columns(&catalogue.params, vec![Vec::new(); n_columns]);
        for (order, npix) in parts.overlapping(cone) {
            let rows = self.partition(catalogue, parts, order, npix)?;
            out.extend(rows.filter(|i| {
                distance_deg(cone.ra, cone.dec, rows.ra[i], rows.dec[i]) <= cone.radius
            }));
        }
        Ok(out)
    }
}

#[cfg(test)]
pub mod tests {
    use std::fs::File;
    use std::sync::Arc;

    use parquet::basic::{Repetition, Type as PhysicalType};
    use parquet::data_type::{DoubleType, FloatType};
    use parquet::file::properties::WriterProperties;
    use parquet::file::writer::SerializedFileWriter;
    use parquet::schema::types::Type;

    use super::*;
    use crate::config::Config;

    /// A source of a test catalogue: ra, dec, magnitude (`None` for null).
    pub type TestSource = (f64, f64, Option<f32>);

    /// Writes a Parquet file with `ra` and `dec` (double) and a nullable `mag` (float).
    pub fn write_parquet(path: &Path, sources: &[TestSource]) {
        let fields = vec![
            Arc::new(
                Type::primitive_type_builder("ra", PhysicalType::DOUBLE)
                    .with_repetition(Repetition::REQUIRED)
                    .build()
                    .unwrap(),
            ),
            Arc::new(
                Type::primitive_type_builder("dec", PhysicalType::DOUBLE)
                    .with_repetition(Repetition::REQUIRED)
                    .build()
                    .unwrap(),
            ),
            Arc::new(
                Type::primitive_type_builder("mag", PhysicalType::FLOAT)
                    .with_repetition(Repetition::OPTIONAL)
                    .build()
                    .unwrap(),
            ),
        ];
        let schema = Arc::new(
            Type::group_type_builder("schema")
                .with_fields(fields)
                .build()
                .unwrap(),
        );
        let file = File::create(path).unwrap();
        let mut writer = SerializedFileWriter::new(
            file,
            schema,
            Arc::new(WriterProperties::default()),
        )
        .unwrap();
        let mut group = writer.next_row_group().unwrap();

        let ra: Vec<f64> = sources.iter().map(|s| s.0).collect();
        let dec: Vec<f64> = sources.iter().map(|s| s.1).collect();
        let mags: Vec<f32> = sources.iter().filter_map(|s| s.2).collect();
        let levels: Vec<i16> = sources.iter().map(|s| i16::from(s.2.is_some())).collect();

        for values in [&ra, &dec] {
            let mut column = group.next_column().unwrap().unwrap();
            column
                .typed::<DoubleType>()
                .write_batch(values, None, None)
                .unwrap();
            column.close().unwrap();
        }
        let mut column = group.next_column().unwrap().unwrap();
        column
            .typed::<FloatType>()
            .write_batch(&mags, Some(&levels), None)
            .unwrap();
        column.close().unwrap();
        group.close().unwrap();
        writer.close().unwrap();
    }

    /// Writes a HATS collection with the sources partitioned at `order`, in the layout
    /// of `hats-rs` (a directory of files per partition) or with a file per partition.
    pub fn write_hats(root: &Path, sources: &[TestSource], order: u8, directories: bool) {
        let object = root.join("object");
        std::fs::create_dir_all(&object).unwrap();
        std::fs::write(
            root.join("collection.properties"),
            "obs_collection=test\n",
        )
        .unwrap();
        std::fs::write(
            object.join("properties"),
            "hats_col_ra=ra\nhats_col_dec=dec\n",
        )
        .unwrap();

        let mut partitions: BTreeMap<u64, Vec<TestSource>> = BTreeMap::new();
        for source in sources {
            let npix = nested::hash(
                order,
                source.0.to_radians(),
                source.1.to_radians(),
            );
            partitions.entry(npix).or_default().push(*source);
        }
        let mut csv = String::from("Norder,Npix\n");
        for (npix, sources) in &partitions {
            let dir = object
                .join("dataset")
                .join(format!("Norder={order}"))
                .join(format!("Dir={}", npix / 10_000 * 10_000));
            std::fs::create_dir_all(&dir).unwrap();
            if directories {
                let dir = dir.join(format!("Npix={npix}"));
                std::fs::create_dir_all(&dir).unwrap();
                let (a, b) = sources.split_at(sources.len() / 2);
                write_parquet(&dir.join("part-000001.parquet"), a);
                write_parquet(&dir.join("part-000002.parquet"), b);
            } else {
                write_parquet(&dir.join(format!("Npix={npix}.parquet")), sources);
            }
            csv.push_str(&format!("{order},{npix}\n"));
        }
        if directories {
            std::fs::write(object.join("partition_info.csv"), csv).unwrap();
        }
    }

    pub fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "sdss-skies-test-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn sources() -> Vec<TestSource> {
        (0..400)
            .map(|i| {
                let ra = 180.0 + (i % 20) as f64 * 0.3;
                let dec = 30.0 + (i / 20) as f64 * 0.3;
                let mag = (i % 3 != 0).then_some(10.0 + (i % 7) as f32);
                (ra, dec, mag)
            })
            .collect()
    }

    fn catalogue(path: &Path) -> Catalogue {
        let config = Config::parse(&format!(
            "source:\n  type: hats\ncatalogues:\n  test:\n    ra_column: ra\n    \
             dec_column: dec\n    mag_column: mag\n    hats_path: {}\n",
            path.display()
        ))
        .unwrap();
        config.catalogues[0].clone()
    }

    #[test]
    fn cone_matches_brute_force() {
        for directories in [true, false] {
            let dir = temp_dir(&format!("cone-{directories}"));
            let sources = sources();
            write_hats(&dir, &sources, 5, directories);
            let catalogue = catalogue(&dir);
            // A small cache, to exercise eviction.
            let reader = HatsReader::new(std::slice::from_ref(&catalogue), 50).unwrap();

            for cone in [
                Cone {
                    ra: 182.0,
                    dec: 32.0,
                    radius: 1.0,
                },
                Cone {
                    ra: 185.7,
                    dec: 35.7,
                    radius: 0.2,
                },
                Cone {
                    ra: 10.0,
                    dec: -30.0,
                    radius: 1.0,
                },
            ] {
                for _ in 0..2 {
                    let rows = reader.cone(&catalogue, cone).unwrap();
                    let mut got: Vec<(f64, f64)> = rows
                        .ra
                        .iter()
                        .copied()
                        .zip(rows.dec.iter().copied())
                        .collect();
                    got.sort_by(|a, b| a.partial_cmp(b).unwrap());
                    let mut expected: Vec<(f64, f64)> = sources
                        .iter()
                        .filter(|s| distance_deg(cone.ra, cone.dec, s.0, s.1) <= cone.radius)
                        .map(|s| (s.0, s.1))
                        .collect();
                    expected.sort_by(|a, b| a.partial_cmp(b).unwrap());
                    assert_eq!(got, expected);
                    assert_eq!(rows.mag.as_ref().unwrap().len(), rows.len());
                }
            }
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn not_a_collection() {
        let dir = temp_dir("empty");
        let err = HatsReader::new(&[catalogue(&dir)], 10).err().unwrap();
        assert!(format!("{err:#}").contains("is not a HATS collection"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Reads a cone from the tycho2 collection in `SDSS_SKIES_TEST_HATS`.
    #[test]
    #[ignore = "needs the HATS collections of the SDSS catalogues"]
    fn real_collection() {
        let root = std::env::var("SDSS_SKIES_TEST_HATS")
            .unwrap_or_else(|_| "/mnt/mako-big/gallegoj/catalogues/hats".to_owned());
        let config = Config::parse(&format!(
            "source:\n  type: hats\n  root: {root}\ncatalogues:\n  tycho2:\n"
        ))
        .unwrap();
        let reader = HatsReader::new(&config.catalogues, DEFAULT_CACHE_ROWS).unwrap();
        let cone = Cone {
            ra: 193.359,
            dec: 37.169,
            radius: 0.75,
        };
        let rows = reader.cone(&config.catalogues[0], cone).unwrap();
        assert!(rows.len() > 10, "{} rows", rows.len());
    }
}
