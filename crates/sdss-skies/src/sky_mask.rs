//! Looks up sky positions in a mask file. The format of the file is described in the
//! `output` module of the binary, which writes it.

use std::fs::File;
use std::path::Path;

use anyhow::{Context, bail, ensure};
use cdshealpix::nested;
use parquet::column::reader::get_typed_column_reader;
use parquet::data_type::{ByteArrayType, DataType, Int32Type, Int64Type};
use parquet::file::reader::{FileReader, SerializedFileReader};
use parquet::file::statistics::Statistics;

/// A mask of valid skies, computed with `sdss-skies mask`.
///
/// The mask is not read whole into memory: each lookup reads the chunk that contains the
/// position, and the last chunk read is kept. To check many positions, sort them by
/// HEALPix pixel (or group them by region) so that each chunk is read only once.
///
/// ```no_run
/// use sdss_skies::SkyMask;
///
/// let mut mask = SkyMask::open("skies_apo_o17.parquet")?;
/// match mask.is_valid(45.0, 30.0)? {
///     Some(true) => println!("valid sky"),
///     Some(false) => println!("not a valid sky"),
///     None => println!("not covered by the mask"),
/// }
/// # Ok::<(), anyhow::Error>(())
/// ```
pub struct SkyMask {
    reader: SerializedFileReader<File>,
    order: u8,
    chunk_order: u8,
    columns: Columns,
    /// The last chunk looked up.
    last: Option<(u64, ChunkPixels)>,
}

/// Indices of the columns of the file.
struct Columns {
    chunk: usize,
    n_valid: usize,
    mask: usize,
}

/// The pixels of a chunk of the mask.
enum ChunkPixels {
    /// The chunk is not in the file.
    Missing,
    /// All the pixels are valid, or none is.
    Uniform(bool),
    /// A bit per pixel, least significant bit first.
    Bits(Vec<u8>),
}

impl SkyMask {
    /// Opens a mask file.
    pub fn open(path: impl AsRef<Path>) -> anyhow::Result<Self> {
        let path = path.as_ref();
        let file =
            File::open(path).with_context(|| format!("failed to open {}", path.display()))?;
        Self::from_file(file).with_context(|| format!("failed to read the mask {}", path.display()))
    }

    fn from_file(file: File) -> anyhow::Result<Self> {
        let reader = SerializedFileReader::new(file)?;
        let schema = reader.metadata().file_metadata().schema_descr_ptr();
        let column = |name: &str| {
            schema
                .columns()
                .iter()
                .position(|column| column.path().string() == name)
                .with_context(|| format!("no column {name:?}; is it an sdss-skies mask?"))
        };
        let (order, chunk_order) = (column("order")?, column("chunk_order")?);
        let columns = Columns {
            chunk: column("chunk")?,
            n_valid: column("n_valid")?,
            mask: column("mask")?,
        };

        // The orders are the same in every row.
        let first_group = (0..reader.num_row_groups())
            .find(|&group| reader.metadata().row_group(group).num_rows() > 0)
            .context("the mask is empty")?;
        let order = u8::try_from(read_value::<Int32Type>(
            &reader,
            first_group,
            order,
            0,
        )?)?;
        let chunk_order = u8::try_from(read_value::<Int32Type>(
            &reader,
            first_group,
            chunk_order,
            0,
        )?)?;
        ensure!(
            chunk_order <= order && order <= cdshealpix::DEPTH_MAX,
            "invalid order {order} and chunk_order {chunk_order}"
        );

        Ok(Self {
            reader,
            order,
            chunk_order,
            columns,
            last: None,
        })
    }

    /// HEALPix order of the pixels of the mask.
    pub fn order(&self) -> u8 {
        self.order
    }

    /// HEALPix order of the chunks of the mask.
    pub fn chunk_order(&self) -> u8 {
        self.chunk_order
    }

    /// Whether the pixel of the mask that contains a position (ICRS, in degrees) is a
    /// valid sky. Returns `None` if the mask does not cover the position, because it was
    /// computed only for some chunks.
    pub fn is_valid(&mut self, ra: f64, dec: f64) -> anyhow::Result<Option<bool>> {
        ensure!(ra.is_finite(), "invalid right ascension {ra}");
        ensure!(
            (-90.0..=90.0).contains(&dec),
            "invalid declination {dec}: it must be between -90 and 90 deg"
        );
        let pixel = nested::hash(
            self.order,
            ra.rem_euclid(360.0).to_radians(),
            dec.to_radians(),
        );
        let shift = 2 * u32::from(self.order - self.chunk_order);
        let chunk = pixel >> shift;
        let bit = pixel - (chunk << shift);

        let pixels = match self.last.take() {
            Some((last, pixels)) if last == chunk => pixels,
            _ => self
                .read_chunk(chunk)
                .with_context(|| format!("failed to read chunk {chunk} of the mask"))?,
        };
        let valid = match &pixels {
            ChunkPixels::Missing => None,
            ChunkPixels::Uniform(valid) => Some(*valid),
            ChunkPixels::Bits(bytes) => Some(bytes[(bit / 8) as usize] & (1 << (bit % 8)) != 0),
        };
        self.last = Some((chunk, pixels));
        Ok(valid)
    }

    /// Reads the pixels of a chunk.
    fn read_chunk(&self, chunk: u64) -> anyhow::Result<ChunkPixels> {
        let Some((group, row)) = self.find_chunk(chunk)? else {
            return Ok(ChunkPixels::Missing);
        };
        let n_pixels = 1u64 << (2 * u32::from(self.order - self.chunk_order));
        let n_valid = read_value::<Int64Type>(&self.reader, group, self.columns.n_valid, row)?;
        let bytes = read_value::<ByteArrayType>(&self.reader, group, self.columns.mask, row)?;

        // The bitmap is empty if all or none of the pixels are valid.
        if bytes.is_empty() {
            return match u64::try_from(n_valid)? {
                0 => Ok(ChunkPixels::Uniform(false)),
                n if n == n_pixels => Ok(ChunkPixels::Uniform(true)),
                n => bail!("the bitmap is empty but {n} of {n_pixels} pixels are valid"),
            };
        }
        ensure!(
            bytes.len() as u64 == n_pixels.div_ceil(8),
            "the bitmap has {} bytes, but the chunk has {n_pixels} pixels",
            bytes.len()
        );
        Ok(ChunkPixels::Bits(bytes.data().to_vec()))
    }

    /// The row group of a chunk and its row in it. Uses the statistics of the row groups,
    /// if they have them, to read only those that can contain the chunk.
    fn find_chunk(&self, chunk: u64) -> anyhow::Result<Option<(usize, usize)>> {
        let chunk = i64::try_from(chunk)?;
        for (i_group, group) in self.reader.metadata().row_groups().iter().enumerate() {
            if let Some(Statistics::Int64(stats)) = group.column(self.columns.chunk).statistics()
                && let (Some(&min), Some(&max)) = (stats.min_opt(), stats.max_opt())
                && !(min..=max).contains(&chunk)
            {
                continue;
            }
            let n_rows = usize::try_from(group.num_rows())?;
            let chunks = read_values::<Int64Type>(
                &self.reader,
                i_group,
                self.columns.chunk,
                0,
                n_rows,
            )?;
            if let Some(row) = chunks.iter().position(|&value| value == chunk) {
                return Ok(Some((i_group, row)));
            }
        }
        Ok(None)
    }
}

/// Reads `n_rows` values of a column in a row group, starting at `row`.
fn read_values<T: DataType>(
    reader: &SerializedFileReader<File>,
    group: usize,
    column: usize,
    row: usize,
    n_rows: usize,
) -> anyhow::Result<Vec<T::T>> {
    let group = reader.get_row_group(group)?;
    let descriptor = group.metadata().column(column).column_descr_ptr();
    let name = descriptor.name();
    ensure!(
        descriptor.physical_type() == T::get_physical_type() && descriptor.max_rep_level() == 0,
        "column {name:?} has an unexpected type"
    );
    let mut values = Vec::with_capacity(n_rows);
    let mut def_levels = Vec::new();
    let mut column = get_typed_column_reader::<T>(group.get_column_reader(column)?);
    column.skip_records(row)?;
    // The columns are nullable if the file was rewritten with another tool.
    column.read_records(n_rows, Some(&mut def_levels), None, &mut values)?;
    ensure!(
        values.len() == n_rows,
        "column {name:?} has null or missing values"
    );
    Ok(values)
}

/// Reads the value of a column at a row of a row group.
fn read_value<T: DataType>(
    reader: &SerializedFileReader<File>,
    group: usize,
    column: usize,
    row: usize,
) -> anyhow::Result<T::T> {
    read_values::<T>(reader, group, column, row, 1)?
        .pop()
        .context("missing value")
}
