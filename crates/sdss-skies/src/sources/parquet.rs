//! Catalogue sources from Parquet files that are not partitioned spatially.
//!
//! A catalogue is a Parquet file or a directory with Parquet files (searched
//! recursively). It is read whole into memory, only the columns needed, the first time
//! it is used, and indexed by HEALPix cell to find the sources in a cone. This is meant
//! for catalogues that fit comfortably in memory; use HATS or the database for large
//! ones.

use std::collections::HashMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{Context, bail};
use cdshealpix::nested;
use parquet::column::reader::{ColumnReader, ColumnReaderImpl};
use parquet::data_type::DataType;
use parquet::file::reader::{FileReader, RowGroupReader, SerializedFileReader};

use super::{Cone, SourceReader, distance_deg};
use crate::catalogue::Rows;
use crate::config::{Catalogue, Location};

/// HEALPix order of the cells the rows of a catalogue are indexed by (about 0.46 deg).
const INDEX_ORDER: u8 = 7;

/// The Parquet files of a catalogue: `path` if it is a file, the Parquet files in it
/// (recursively) if it is a directory, or `<path>.parquet`.
pub fn catalogue_files(path: &Path) -> anyhow::Result<Vec<PathBuf>> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) -> anyhow::Result<()> {
        for entry in
            std::fs::read_dir(dir).with_context(|| format!("failed to list {}", dir.display()))?
        {
            let path = entry?.path();
            if path.is_dir() {
                walk(&path, out)?;
            } else if path.extension().is_some_and(|ext| ext == "parquet") {
                out.push(path);
            }
        }
        Ok(())
    }

    if path.is_file() {
        return Ok(vec![path.to_owned()]);
    }
    if path.is_dir() {
        let mut files = Vec::new();
        walk(path, &mut files)?;
        files.sort();
        if files.is_empty() {
            bail!("no Parquet files in {}", path.display());
        }
        return Ok(files);
    }
    let mut with_ext = path.as_os_str().to_owned();
    with_ext.push(".parquet");
    let with_ext = PathBuf::from(with_ext);
    if with_ext.is_file() {
        return Ok(vec![with_ext]);
    }
    bail!("{} not found", path.display())
}

/// The rows of a catalogue, sorted by HEALPix cell at [`INDEX_ORDER`].
#[derive(Debug)]
struct Indexed {
    rows: Rows,
    /// First and last (exclusive) row of each cell.
    cells: HashMap<u64, (usize, usize)>,
}

impl Indexed {
    fn new(rows: Rows) -> Self {
        let hash = |i: usize| {
            nested::hash(
                INDEX_ORDER,
                rows.ra[i].to_radians(),
                rows.dec[i].to_radians(),
            )
        };
        // Rows without a valid position are dropped.
        let mut order: Vec<(u64, usize)> = (0..rows.len())
            .filter(|&i| rows.ra[i].is_finite() && rows.dec[i].is_finite())
            .map(|i| (hash(i), i))
            .collect();
        order.sort_unstable();

        let rows = rows.take(order.iter().map(|&(_, i)| i));
        let mut cells = HashMap::new();
        let mut start = 0;
        for (i, &(cell, _)) in order.iter().enumerate() {
            if i + 1 == order.len() || order[i + 1].0 != cell {
                cells.insert(cell, (start, i + 1));
                start = i + 1;
            }
        }
        Self { rows, cells }
    }

    fn cone(&self, cone: Cone) -> Rows {
        let coverage = nested::cone_coverage_approx(
            INDEX_ORDER,
            cone.ra.to_radians(),
            cone.dec.to_radians(),
            cone.radius.to_radians(),
        );
        let rows = &self.rows;
        let indices = coverage
            .flat_iter()
            .filter_map(|cell| self.cells.get(&cell))
            .flat_map(|&(start, end)| start..end)
            .filter(|&i| distance_deg(cone.ra, cone.dec, rows.ra[i], rows.dec[i]) <= cone.radius);
        rows.take(indices)
    }
}

/// Reads catalogues from Parquet files.
pub struct ParquetReader {
    catalogues: HashMap<String, (PathBuf, OnceLock<anyhow::Result<Indexed>>)>,
}

impl ParquetReader {
    /// Checks the files of the catalogues read from Parquet; the others are ignored.
    pub fn new(catalogues: &[Catalogue]) -> anyhow::Result<Self> {
        let mut out = HashMap::new();
        for catalogue in catalogues {
            if let Location::Parquet(path) = &catalogue.location {
                catalogue_files(path).with_context(|| format!("catalogue {}", catalogue.name))?;
                out.insert(
                    catalogue.name.clone(),
                    (path.clone(), OnceLock::new()),
                );
            }
        }
        Ok(Self { catalogues: out })
    }

    fn load(catalogue: &Catalogue, path: &Path) -> anyhow::Result<Indexed> {
        let names = Rows::columns(&catalogue.params);
        let mut rows = Rows::from_columns(&catalogue.params, vec![Vec::new(); names.len()]);
        for file in catalogue_files(path)? {
            let columns = read_columns(&file, &names)?;
            rows.extend(Rows::from_columns(&catalogue.params, columns));
        }
        log::info!(
            "{}: read {} rows from {}.",
            catalogue.name,
            rows.len(),
            path.display()
        );
        Ok(Indexed::new(rows))
    }
}

impl SourceReader for ParquetReader {
    fn cone(&self, catalogue: &Catalogue, cone: Cone) -> anyhow::Result<Rows> {
        let (path, indexed) = self
            .catalogues
            .get(&catalogue.name)
            .with_context(|| format!("no Parquet files for {}", catalogue.name))?;
        match indexed.get_or_init(|| Self::load(catalogue, path)) {
            Ok(indexed) => Ok(indexed.cone(cone)),
            Err(err) => bail!("failed to read {}: {err:#}", catalogue.name),
        }
    }
}

/// Reads the given columns of a Parquet file as `f64`, with `NaN` for nulls.
pub fn read_columns(path: &Path, names: &[&str]) -> anyhow::Result<Vec<Vec<f64>>> {
    let file = File::open(path).with_context(|| format!("failed to open {}", path.display()))?;
    let reader = SerializedFileReader::new(file)
        .with_context(|| format!("failed to read {}", path.display()))?;
    let schema = reader.metadata().file_metadata().schema_descr_ptr();

    let indices = names
        .iter()
        .map(|name| {
            schema
                .columns()
                .iter()
                .position(|column| column.path().string() == *name)
                .with_context(|| format!("no column {name:?} in {}", path.display()))
        })
        .collect::<anyhow::Result<Vec<usize>>>()?;

    let n_rows = usize::try_from(reader.metadata().file_metadata().num_rows())?;
    let mut columns = vec![Vec::with_capacity(n_rows); names.len()];
    for i_group in 0..reader.num_row_groups() {
        let group = reader.get_row_group(i_group)?;
        let group_rows = usize::try_from(group.metadata().num_rows())?;
        for ((column, &index), name) in columns.iter_mut().zip(&indices).zip(names) {
            read_column(group.as_ref(), index, group_rows, column)
                .with_context(|| format!("failed to read {name:?} in {}", path.display()))?;
        }
    }
    Ok(columns)
}

/// Appends a numeric column of a row group to `out`.
fn read_column(
    group: &dyn RowGroupReader,
    index: usize,
    n_rows: usize,
    out: &mut Vec<f64>,
) -> anyhow::Result<()> {
    let max_def = group
        .metadata()
        .column(index)
        .column_descr()
        .max_def_level();
    match group.get_column_reader(index)? {
        ColumnReader::DoubleColumnReader(reader) => read_typed(reader, n_rows, max_def, out, |v| v),
        ColumnReader::FloatColumnReader(reader) => {
            read_typed(reader, n_rows, max_def, out, f64::from)
        }
        ColumnReader::Int32ColumnReader(reader) => {
            read_typed(reader, n_rows, max_def, out, f64::from)
        }
        ColumnReader::Int64ColumnReader(reader) => {
            read_typed(reader, n_rows, max_def, out, |v| v as f64)
        }
        _ => bail!("column {index} is not numeric"),
    }
}

fn read_typed<T: DataType>(
    mut reader: ColumnReaderImpl<T>,
    n_rows: usize,
    max_def: i16,
    out: &mut Vec<f64>,
    convert: impl Fn(T::T) -> f64,
) -> anyhow::Result<()>
where
    T::T: Copy,
{
    let mut values: Vec<T::T> = Vec::with_capacity(n_rows);
    let mut levels: Vec<i16> = Vec::with_capacity(n_rows);
    let mut n_read = 0;
    while n_read < n_rows {
        let def_levels = (max_def > 0).then_some(&mut levels);
        let (records, _, _) =
            reader.read_records(n_rows - n_read, def_levels, None, &mut values)?;
        if records == 0 {
            break;
        }
        n_read += records;
    }
    if n_read != n_rows {
        bail!("expected {n_rows} rows, read {n_read}");
    }

    if max_def == 0 {
        out.extend(values.into_iter().map(convert));
    } else {
        let mut values = values.into_iter();
        for level in levels {
            if level == max_def {
                out.push(convert(values.next().context("missing value")?));
            } else {
                out.push(f64::NAN);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::sources::hats::tests::{TestSource, temp_dir, write_parquet};

    #[test]
    fn read_columns_with_nulls() {
        let dir = temp_dir("columns");
        let path = dir.join("test.parquet");
        write_parquet(&path, &[(1.0, 2.0, Some(3.0)), (4.0, 5.0, None)]);
        let columns = read_columns(&path, &["mag", "ra"]).unwrap();
        assert_eq!(columns[0][0], 3.0);
        assert!(columns[0][1].is_nan());
        assert_eq!(columns[1], [1.0, 4.0]);
        assert!(read_columns(&path, &["nope"]).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn files() {
        let dir = temp_dir("files");
        std::fs::create_dir_all(dir.join("a/b")).unwrap();
        for file in [
            "a/2.parquet",
            "a/b/1.parquet",
            "a/notes.txt",
            "single.parquet",
        ] {
            std::fs::write(dir.join(file), "").unwrap();
        }
        assert_eq!(
            catalogue_files(&dir.join("a")).unwrap(),
            [dir.join("a/2.parquet"), dir.join("a/b/1.parquet")]
        );
        assert_eq!(
            catalogue_files(&dir.join("single")).unwrap(),
            [dir.join("single.parquet")]
        );
        assert!(catalogue_files(&dir.join("missing")).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn cone_matches_brute_force() {
        let dir = temp_dir("parquet-cone");
        let sources: Vec<TestSource> = (0..600)
            .map(|i| {
                let ra = (355.0 + (i % 30) as f64 * 0.4) % 360.0;
                let dec = -5.0 + (i / 30) as f64 * 0.5;
                (ra, dec, (i % 2 == 0).then_some(12.0))
            })
            .collect();
        let (a, b) = sources.split_at(250);
        std::fs::create_dir_all(dir.join("cat")).unwrap();
        write_parquet(&dir.join("cat/part-1.parquet"), a);
        write_parquet(&dir.join("cat/part-2.parquet"), b);

        let config = Config::parse(&format!(
            "source:\n  type: parquet\n  root: {}\ncatalogues:\n  cat:\n    \
             ra_column: ra\n    dec_column: dec\n    mag_column: mag\n",
            dir.display()
        ))
        .unwrap();
        let catalogue = &config.catalogues[0];
        let reader = ParquetReader::new(&config.catalogues).unwrap();

        // Cones across RA = 0.
        for (ra, dec, radius) in [(0.0, 0.0, 2.0), (359.0, 3.0, 0.7), (100.0, 0.0, 1.0)] {
            let cone = Cone { ra, dec, radius };
            let rows = reader.cone(catalogue, cone).unwrap();
            let mut got: Vec<(f64, f64)> = rows
                .ra
                .iter()
                .copied()
                .zip(rows.dec.iter().copied())
                .collect();
            got.sort_by(|a, b| a.partial_cmp(b).unwrap());
            let mut expected: Vec<(f64, f64)> = sources
                .iter()
                .filter(|s| distance_deg(ra, dec, s.0, s.1) <= radius)
                .map(|s| (s.0, s.1))
                .collect();
            expected.sort_by(|a, b| a.partial_cmp(b).unwrap());
            assert_eq!(got, expected);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}
