//! The sky catalogue file: a Parquet file with a row per sky, ordered by pixel.
//!
//! | Column | Type | Description |
//! | --- | --- | --- |
//! | `pix_<nside>` | int64 | NESTED index of the pixel at `order` (`nside = 2^order`). |
//! | `ra`, `dec` | double | Coordinates of the pixel centre, in degrees. |
//! | `tile_<nside>` | int64 | NESTED index of the chunk at `chunk_order`. |
//! | `down_pix` | int64 | NESTED index of the sampling pixel at `sampling.order`. |
//! | `valid_<alias>` | boolean | The sky is not within the exclusion radius of any source of the catalogue. |
//! | `selected_<alias>` | boolean | The sky was selected for the catalogue. |
//! | `sep_neighbour_<alias>` | float, nullable | Distance to the nearest source of the catalogue, in arcsec; null if there is none within the margin. |
//! | `mag_neighbour_<alias>` | float, nullable | Magnitude of the nearest source, if the catalogue has a magnitude column; null if it is null or there is no source within the margin. |
//!
//! The configuration and the parameters of the catalogue are stored as JSON in the
//! `sdss_skies` key of the file metadata.

use std::fs::File;
use std::path::Path;
use std::sync::Arc;

use anyhow::Context;
use parquet::basic::{Compression, Repetition, Type as PhysicalType, ZstdLevel};
use parquet::data_type::{BoolType, DataType, DoubleType, FloatType, Int64Type};
use parquet::file::metadata::KeyValue;
use parquet::file::properties::WriterProperties;
use parquet::file::writer::{SerializedFileWriter, SerializedRowGroupWriter};
use parquet::schema::types::Type;

use crate::config::Config;
use crate::output::METADATA_KEY;
use crate::sky_catalogue::ChunkSkies;

/// Writes the sky catalogue file, in row groups with the skies of `row_group_size` chunks.
pub struct SkyWriter {
    writer: SerializedFileWriter<File>,
    /// Whether each catalogue has a `mag_neighbour` column.
    has_mag: Vec<bool>,
    row_group_size: usize,
    /// Chunks not written yet, fewer than `row_group_size`.
    pending: Vec<ChunkSkies>,
}

impl SkyWriter {
    /// Creates the file for the catalogues of `config`, with `metadata` (JSON) in the
    /// [`METADATA_KEY`] of the metadata, and the skies of `config.row_group_size` chunks
    /// per row group.
    pub fn create(path: &Path, config: &Config, metadata: String) -> anyhow::Result<Self> {
        let file =
            File::create(path).with_context(|| format!("failed to create {}", path.display()))?;
        let column = |name: &str, physical: PhysicalType, repetition: Repetition| {
            Type::primitive_type_builder(name, physical)
                .with_repetition(repetition)
                .build()
                .map(Arc::new)
        };
        let required = Repetition::REQUIRED;
        let optional = Repetition::OPTIONAL;

        let mut fields = vec![
            column(
                &format!("pix_{}", 1u64 << config.order),
                PhysicalType::INT64,
                required,
            )?,
            column("ra", PhysicalType::DOUBLE, required)?,
            column("dec", PhysicalType::DOUBLE, required)?,
            column(
                &format!("tile_{}", 1u64 << config.chunk_order),
                PhysicalType::INT64,
                required,
            )?,
            column("down_pix", PhysicalType::INT64, required)?,
        ];
        let mut has_mag = Vec::new();
        for catalogue in &config.catalogues {
            let alias = &catalogue.alias;
            fields.push(column(
                &format!("valid_{alias}"),
                PhysicalType::BOOLEAN,
                required,
            )?);
            fields.push(column(
                &format!("selected_{alias}"),
                PhysicalType::BOOLEAN,
                required,
            )?);
            fields.push(column(
                &format!("sep_neighbour_{alias}"),
                PhysicalType::FLOAT,
                optional,
            )?);
            let mag = catalogue.params.mag_column.is_some();
            if mag {
                fields.push(column(
                    &format!("mag_neighbour_{alias}"),
                    PhysicalType::FLOAT,
                    optional,
                )?);
            }
            has_mag.push(mag);
        }
        let schema = Type::group_type_builder("schema")
            .with_fields(fields)
            .build()?;

        let properties = WriterProperties::builder()
            .set_compression(Compression::ZSTD(ZstdLevel::try_new(3)?))
            .set_key_value_metadata(Some(vec![KeyValue::new(
                METADATA_KEY.to_owned(),
                metadata,
            )]))
            .build();
        let writer = SerializedFileWriter::new(file, Arc::new(schema), Arc::new(properties))?;
        Ok(Self {
            writer,
            has_mag,
            row_group_size: config.row_group_size.max(1),
            pending: Vec::new(),
        })
    }

    /// Adds the skies of some chunks, and writes the row groups that are complete.
    pub fn write(&mut self, chunks: Vec<ChunkSkies>) -> anyhow::Result<()> {
        self.pending.extend(chunks);
        while self.pending.len() >= self.row_group_size {
            let rest = self.pending.split_off(self.row_group_size);
            let group = std::mem::replace(&mut self.pending, rest);
            self.write_group(&group)?;
        }
        Ok(())
    }

    /// Writes the skies of some chunks as a row group.
    fn write_group(&mut self, chunks: &[ChunkSkies]) -> anyhow::Result<()> {
        let rows: Vec<(u64, &crate::sky_catalogue::Sky)> = chunks
            .iter()
            .flat_map(|chunk| chunk.skies.iter().map(move |sky| (chunk.chunk, sky)))
            .collect();
        if rows.is_empty() {
            return Ok(());
        }

        let mut group = self.writer.next_row_group()?;
        let int64 = |f: fn(u64, &crate::sky_catalogue::Sky) -> u64| {
            rows.iter()
                .map(|&(chunk, sky)| f(chunk, sky) as i64)
                .collect::<Vec<i64>>()
        };
        write_column::<Int64Type>(&mut group, &int64(|_, sky| sky.pix), None)?;
        let ra: Vec<f64> = rows.iter().map(|(_, sky)| sky.ra).collect();
        write_column::<DoubleType>(&mut group, &ra, None)?;
        let dec: Vec<f64> = rows.iter().map(|(_, sky)| sky.dec).collect();
        write_column::<DoubleType>(&mut group, &dec, None)?;
        write_column::<Int64Type>(&mut group, &int64(|chunk, _| chunk), None)?;
        write_column::<Int64Type>(&mut group, &int64(|_, sky| sky.down_pix), None)?;

        for (i, &has_mag) in self.has_mag.iter().enumerate() {
            let valid: Vec<bool> = rows.iter().map(|(_, sky)| sky.flags[i].valid).collect();
            write_column::<BoolType>(&mut group, &valid, None)?;
            let selected: Vec<bool> = rows.iter().map(|(_, sky)| sky.flags[i].selected).collect();
            write_column::<BoolType>(&mut group, &selected, None)?;
            let sep: Vec<Option<f32>> = rows
                .iter()
                .map(|(_, sky)| sky.flags[i].neighbour.sep)
                .collect();
            write_optional::<FloatType>(&mut group, &sep)?;
            if has_mag {
                let mag: Vec<Option<f32>> = rows
                    .iter()
                    .map(|(_, sky)| sky.flags[i].neighbour.mag)
                    .collect();
                write_optional::<FloatType>(&mut group, &mag)?;
            }
        }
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

/// Writes the next column of a row group.
fn write_column<T: DataType>(
    group: &mut SerializedRowGroupWriter<'_, File>,
    values: &[T::T],
    definition_levels: Option<&[i16]>,
) -> anyhow::Result<()> {
    let mut column = group.next_column()?.context("missing column")?;
    column
        .typed::<T>()
        .write_batch(values, definition_levels, None)?;
    column.close()?;
    Ok(())
}

/// Writes the next column of a row group, which is nullable.
fn write_optional<T: DataType>(
    group: &mut SerializedRowGroupWriter<'_, File>,
    values: &[Option<T::T>],
) -> anyhow::Result<()>
where
    T::T: Clone,
{
    let levels: Vec<i16> = values.iter().map(|v| i16::from(v.is_some())).collect();
    let present: Vec<T::T> = values.iter().flatten().cloned().collect();
    write_column::<T>(group, &present, Some(&levels))
}

#[cfg(test)]
pub mod tests {
    use parquet::file::reader::{FileReader, SerializedFileReader};
    use parquet::record::Field;

    use super::*;

    /// A row of the sky catalogue file, with the columns of each catalogue as arrays (two
    /// catalogues; the magnitude columns are not read).
    #[derive(Debug, Clone, PartialEq)]
    pub struct Row {
        pub pix: i64,
        pub ra: f64,
        pub dec: f64,
        pub tile: i64,
        pub down_pix: i64,
        pub valid: [bool; 2],
        pub selected: [bool; 2],
        pub sep: [Option<f32>; 2],
    }

    /// Reads a sky catalogue file with two catalogues: its metadata, the column names, and
    /// the rows.
    pub fn read_skies(path: &Path) -> (serde_json::Value, Vec<String>, Vec<Row>) {
        let reader = SerializedFileReader::new(File::open(path).unwrap()).unwrap();
        let file_metadata = reader.metadata().file_metadata();
        let metadata = file_metadata
            .key_value_metadata()
            .unwrap()
            .iter()
            .find(|kv| kv.key == METADATA_KEY)
            .and_then(|kv| kv.value.clone())
            .unwrap();
        let columns: Vec<String> = file_metadata
            .schema_descr()
            .columns()
            .iter()
            .map(|c| c.name().to_owned())
            .collect();
        let rows = reader
            .get_row_iter(None)
            .unwrap()
            .map(|row| {
                let row = row.unwrap();
                let get = |name: &str| {
                    row.get_column_iter()
                        .find(|(n, _)| n.starts_with(name))
                        .map(|(_, f)| f.clone())
                        .unwrap()
                };
                let int = |name: &str| match get(name) {
                    Field::Long(v) => v,
                    f => panic!("unexpected {f:?}"),
                };
                let double = |name: &str| match get(name) {
                    Field::Double(v) => v,
                    f => panic!("unexpected {f:?}"),
                };
                let flags = |prefix: &str| -> Vec<Field> {
                    row.get_column_iter()
                        .filter(|(n, _)| n.starts_with(prefix))
                        .map(|(_, f)| f.clone())
                        .collect()
                };
                let bools = |prefix: &str| -> [bool; 2] {
                    let values: Vec<bool> = flags(prefix)
                        .into_iter()
                        .map(|f| match f {
                            Field::Bool(v) => v,
                            f => panic!("unexpected {f:?}"),
                        })
                        .collect();
                    values.try_into().unwrap()
                };
                let seps: Vec<Option<f32>> = flags("sep_neighbour_")
                    .into_iter()
                    .map(|f| match f {
                        Field::Float(v) => Some(v),
                        Field::Null => None,
                        f => panic!("unexpected {f:?}"),
                    })
                    .collect();
                Row {
                    pix: int("pix_"),
                    ra: double("ra"),
                    dec: double("dec"),
                    tile: int("tile_"),
                    down_pix: int("down_pix"),
                    valid: bools("valid_"),
                    selected: bools("selected_"),
                    sep: seps.try_into().unwrap(),
                }
            })
            .collect();
        (
            serde_json::from_str(&metadata).unwrap(),
            columns,
            rows,
        )
    }
}
