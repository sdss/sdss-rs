//! The mask file: a Parquet file with a row per chunk.
//!
//! | Column | Type | Description |
//! | --- | --- | --- |
//! | `order` | uint8 | HEALPix order of the pixels of the mask (the same in every row). |
//! | `chunk_order` | uint8 | HEALPix order of the chunks (the same in every row). |
//! | `chunk` | uint64 | NESTED index of the chunk at `chunk_order`. |
//! | `n_valid` | uint64 | Number of valid sky pixels in the chunk. |
//! | `mask` | binary | Bitmap of the `4^(order - chunk_order)` pixels of the chunk, in NESTED order, least significant bit first; a bit is set if the pixel is a valid sky. Empty if all or none of the pixels are valid. |
//!
//! The configuration and the parameters of the mask are stored as JSON in the
//! `sdss_skies` key of the file metadata.

use std::fs::File;
use std::path::Path;
use std::sync::Arc;

use anyhow::Context;
use parquet::basic::{
    Compression, IntType, LogicalType, Repetition, Type as PhysicalType, ZstdLevel,
};
use parquet::data_type::{ByteArray, ByteArrayType, Int32Type, Int64Type};
use parquet::file::metadata::KeyValue;
use parquet::file::properties::{EnabledStatistics, WriterProperties};
use parquet::file::writer::SerializedFileWriter;
use parquet::schema::types::{ColumnPath, Type};

use crate::chunk::Bitmap;

/// Key of the file metadata with the parameters of the mask.
pub const METADATA_KEY: &str = "sdss_skies";

/// The mask of a chunk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChunkMask {
    pub chunk: u64,
    pub mask: Bitmap,
}

impl ChunkMask {
    pub fn n_valid(&self) -> u64 {
        self.mask.count_ones()
    }

    /// The bytes stored for the mask: empty if all or none of the pixels are valid.
    fn stored_bytes(&self) -> &[u8] {
        let n_valid = self.n_valid();
        if n_valid == 0 || n_valid == self.mask.len() {
            &[]
        } else {
            self.mask.as_bytes()
        }
    }
}

/// Writes the mask file, in row groups of `row_group_size` chunks.
pub struct MaskWriter {
    writer: SerializedFileWriter<File>,
    order: u8,
    chunk_order: u8,
    row_group_size: usize,
    /// Chunks not written yet, fewer than `row_group_size`.
    pending: Vec<ChunkMask>,
}

impl MaskWriter {
    /// Creates the file for a mask at `order` in chunks at `chunk_order`, with `metadata`
    /// (JSON) in the [`METADATA_KEY`] of the metadata, and `row_group_size` chunks per row
    /// group.
    pub fn create(
        path: &Path,
        order: u8,
        chunk_order: u8,
        row_group_size: usize,
        metadata: String,
    ) -> anyhow::Result<Self> {
        let file =
            File::create(path).with_context(|| format!("failed to create {}", path.display()))?;
        let unsigned = |name: &str, physical: PhysicalType, bit_width: i8| {
            Type::primitive_type_builder(name, physical)
                .with_repetition(Repetition::REQUIRED)
                .with_logical_type(Some(LogicalType::Integer(IntType {
                    bit_width,
                    is_signed: false,
                })))
                .build()
        };
        let mask = Type::primitive_type_builder("mask", PhysicalType::BYTE_ARRAY)
            .with_repetition(Repetition::REQUIRED)
            .build()?;
        let schema = Type::group_type_builder("schema")
            .with_fields(vec![
                Arc::new(unsigned("order", PhysicalType::INT32, 8)?),
                Arc::new(unsigned("chunk_order", PhysicalType::INT32, 8)?),
                Arc::new(unsigned("chunk", PhysicalType::INT64, 64)?),
                Arc::new(unsigned("n_valid", PhysicalType::INT64, 64)?),
                Arc::new(mask),
            ])
            .build()?;

        let mask_path = ColumnPath::from("mask");
        let properties = WriterProperties::builder()
            .set_compression(Compression::ZSTD(ZstdLevel::try_new(3)?))
            .set_dictionary_enabled(false)
            .set_column_statistics_enabled(mask_path, EnabledStatistics::None)
            .set_key_value_metadata(Some(vec![KeyValue::new(
                METADATA_KEY.to_owned(),
                metadata,
            )]))
            .build();
        let writer = SerializedFileWriter::new(file, Arc::new(schema), Arc::new(properties))?;
        Ok(Self {
            writer,
            order,
            chunk_order,
            row_group_size: row_group_size.max(1),
            pending: Vec::new(),
        })
    }

    /// Adds the masks of some chunks, and writes the row groups that are complete.
    pub fn write(&mut self, masks: Vec<ChunkMask>) -> anyhow::Result<()> {
        self.pending.extend(masks);
        while self.pending.len() >= self.row_group_size {
            let rest = self.pending.split_off(self.row_group_size);
            let group = std::mem::replace(&mut self.pending, rest);
            self.write_group(&group)?;
        }
        Ok(())
    }

    /// Writes the masks of some chunks as a row group.
    fn write_group(&mut self, masks: &[ChunkMask]) -> anyhow::Result<()> {
        if masks.is_empty() {
            return Ok(());
        }
        let n_pixels = 1u64 << (2 * u32::from(self.order - self.chunk_order));
        debug_assert!(masks.iter().all(|m| m.mask.len() == n_pixels));
        let orders = vec![i32::from(self.order); masks.len()];
        let chunk_orders = vec![i32::from(self.chunk_order); masks.len()];
        let chunks: Vec<i64> = masks.iter().map(|m| m.chunk as i64).collect();
        let n_valid: Vec<i64> = masks.iter().map(|m| m.n_valid() as i64).collect();
        let bytes: Vec<ByteArray> = masks
            .iter()
            .map(|m| ByteArray::from(m.stored_bytes().to_vec()))
            .collect();

        let mut group = self.writer.next_row_group()?;
        for values in [&orders, &chunk_orders] {
            let mut column = group.next_column()?.context("missing column")?;
            column
                .typed::<Int32Type>()
                .write_batch(values, None, None)?;
            column.close()?;
        }
        for values in [&chunks, &n_valid] {
            let mut column = group.next_column()?.context("missing column")?;
            column
                .typed::<Int64Type>()
                .write_batch(values, None, None)?;
            column.close()?;
        }
        let mut column = group.next_column()?.context("missing column")?;
        column
            .typed::<ByteArrayType>()
            .write_batch(&bytes, None, None)?;
        column.close()?;
        group.close()?;
        Ok(())
    }

    /// Writes the remaining chunks and closes the file.
    pub fn close(mut self) -> anyhow::Result<()> {
        let pending = std::mem::take(&mut self.pending);
        self.write_group(&pending)?;
        self.writer.close()?;
        Ok(())
    }
}

#[cfg(test)]
pub mod tests {
    use parquet::file::reader::{FileReader, SerializedFileReader};
    use parquet::record::Field;

    use super::*;
    use crate::sources::hats::tests::temp_dir;

    /// A row of the mask file: chunk, n_valid and mask bytes.
    pub type Row = (u64, u64, Vec<u8>);

    /// Reads a mask file: its metadata, the `order` and `chunk_order` of each row, and
    /// the rest of the rows.
    pub fn read_mask(path: &Path) -> (serde_json::Value, Vec<(u8, u8)>, Vec<Row>) {
        let reader = SerializedFileReader::new(File::open(path).unwrap()).unwrap();
        let metadata = reader
            .metadata()
            .file_metadata()
            .key_value_metadata()
            .unwrap()
            .iter()
            .find(|kv| kv.key == METADATA_KEY)
            .and_then(|kv| kv.value.clone())
            .unwrap();
        let (orders, rows) = reader
            .get_row_iter(None)
            .unwrap()
            .map(|row| {
                let row = row.unwrap();
                let fields: Vec<&Field> = row.get_column_iter().map(|(_, f)| f).collect();
                match fields[..] {
                    [
                        Field::UByte(order),
                        Field::UByte(chunk_order),
                        Field::ULong(chunk),
                        Field::ULong(n_valid),
                        Field::Bytes(mask),
                    ] => (
                        (*order, *chunk_order),
                        (*chunk, *n_valid, mask.data().to_vec()),
                    ),
                    _ => panic!("unexpected row {row:?}"),
                }
            })
            .unzip();
        (
            serde_json::from_str(&metadata).unwrap(),
            orders,
            rows,
        )
    }

    #[test]
    fn round_trip() {
        let dir = temp_dir("output");
        let path = dir.join("mask.parquet");
        let full = Bitmap::full(64);
        let mut partial = Bitmap::full(64);
        partial.clear(3);
        let mut empty = Bitmap::full(64);
        for bit in 0..64 {
            empty.clear(bit);
        }

        // Row groups of 2 chunks, written in calls of 1 and 2 chunks.
        let mut writer = MaskWriter::create(&path, 5, 2, 2, r#"{"order": 5}"#.to_owned()).unwrap();
        writer
            .write(vec![ChunkMask {
                chunk: 0,
                mask: full,
            }])
            .unwrap();
        writer
            .write(vec![
                ChunkMask {
                    chunk: 1,
                    mask: partial.clone(),
                },
                ChunkMask {
                    chunk: 2,
                    mask: empty,
                },
            ])
            .unwrap();
        writer.close().unwrap();

        let reader = SerializedFileReader::new(File::open(&path).unwrap()).unwrap();
        let groups: Vec<i64> = reader
            .metadata()
            .row_groups()
            .iter()
            .map(|group| group.num_rows())
            .collect();
        assert_eq!(groups, [2, 1]);

        let (metadata, orders, rows) = read_mask(&path);
        assert_eq!(metadata["order"], 5);
        assert_eq!(orders, [(5, 2); 3]);
        assert_eq!(
            rows,
            [
                (0, 64, vec![]),
                (1, 63, partial.as_bytes().to_vec()),
                (2, 0, vec![])
            ]
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}
