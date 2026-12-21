//! Reading the observatory and configuration ID of a Parquet `confSummary` file, and the
//! key of the file in the bucket.
//!
//! The files are written by jaeger with the `FIBERMAP` columns followed by the header
//! keywords as columns, so every row has the same `observatory` and `configuration_id`.

use std::fmt;

use anyhow::{Context, bail};
use bytes::Bytes;
use parquet::file::reader::{FileReader, SerializedFileReader};
use parquet::record::Field;
use parquet::schema::types::Type;

const OBSERVATORY: &str = "observatory";
const CONFIGURATION_ID: &str = "configuration_id";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Observatory {
    Apo,
    Lco,
}

impl Observatory {
    fn parse(value: &str) -> anyhow::Result<Self> {
        match value.trim().to_ascii_uppercase().as_str() {
            "APO" => Ok(Self::Apo),
            "LCO" => Ok(Self::Lco),
            _ => bail!("unknown observatory {value:?}"),
        }
    }

    /// The name used in the paths, in lowercase.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Apo => "apo",
            Self::Lco => "lco",
        }
    }
}

impl fmt::Display for Observatory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// What is needed from a `confSummary` file to place it in the bucket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Summary {
    pub observatory: Observatory,
    pub configuration_id: u64,
}

impl Summary {
    /// Reads the observatory and configuration ID from the contents of a Parquet file.
    /// Only those two columns are read. Fails if they are missing, if they are null in
    /// all the rows, or if they differ between rows.
    pub fn read(data: Bytes) -> anyhow::Result<Self> {
        let reader = SerializedFileReader::new(data).context("not a valid Parquet file")?;
        let schema = reader.metadata().file_metadata().schema();
        let fields: Vec<_> = schema
            .get_fields()
            .iter()
            .filter(|field| [OBSERVATORY, CONFIGURATION_ID].contains(&field.name()))
            .cloned()
            .collect();
        for column in [OBSERVATORY, CONFIGURATION_ID] {
            if !fields.iter().any(|field| field.name() == column) {
                bail!("the file has no {column} column");
            }
        }
        let projection = Type::group_type_builder(schema.name())
            .with_fields(fields)
            .build()?;

        let mut observatory: Option<String> = None;
        let mut configuration_id: Option<i64> = None;
        for row in reader.get_row_iter(Some(projection))? {
            let row = row.context("failed to read a row")?;
            for (name, field) in row.get_column_iter() {
                match (name.as_str(), field) {
                    (_, Field::Null) => {}
                    (OBSERVATORY, Field::Str(value)) => set(&mut observatory, value, name)?,
                    (CONFIGURATION_ID, field) => {
                        let Some(value) = as_i64(field) else {
                            bail!("{name} is not an integer: {field}");
                        };
                        set(&mut configuration_id, &value, name)?;
                    }
                    (_, field) => bail!("unexpected value of {name}: {field}"),
                }
            }
        }

        let Some(observatory) = observatory else {
            bail!("{OBSERVATORY} is null or the file has no rows");
        };
        let Some(configuration_id) = configuration_id else {
            bail!("{CONFIGURATION_ID} is null or the file has no rows");
        };
        Ok(Self {
            observatory: Observatory::parse(&observatory)?,
            configuration_id: u64::try_from(configuration_id)
                .with_context(|| format!("invalid {CONFIGURATION_ID} {configuration_id}"))?,
        })
    }

    /// The path of the file in the bucket, relative to the prefix:
    /// `summary_files/<observatory>/<NNN>XXX/<NNNN>XX/<file_name>`, grouping the files by
    /// thousands and hundreds of configuration ID as in `sdsscore`.
    pub fn path(&self, file_name: &str) -> String {
        format!(
            "summary_files/{}/{:03}XXX/{:04}XX/{file_name}",
            self.observatory,
            self.configuration_id / 1000,
            self.configuration_id / 100
        )
    }
}

/// Sets `slot` to `value`, failing if it already has a different value.
fn set<T: PartialEq + Clone + fmt::Debug>(
    slot: &mut Option<T>,
    value: &T,
    name: &str,
) -> anyhow::Result<()> {
    match slot {
        None => *slot = Some(value.clone()),
        Some(current) if current == value => {}
        Some(current) => {
            bail!("{name} is not the same in all the rows ({current:?} and {value:?})")
        }
    }
    Ok(())
}

fn as_i64(field: &Field) -> Option<i64> {
    match *field {
        Field::Byte(v) => Some(v.into()),
        Field::Short(v) => Some(v.into()),
        Field::Int(v) => Some(v.into()),
        Field::Long(v) => Some(v),
        Field::UByte(v) => Some(v.into()),
        Field::UShort(v) => Some(v.into()),
        Field::UInt(v) => Some(v.into()),
        Field::ULong(v) => i64::try_from(v).ok(),
        _ => None,
    }
}

/// Whether a file name is that of a Parquet `confSummary` file (`confSummary*.parquet`).
/// Hidden files, like the temporary files that jaeger writes before renaming them, never
/// match.
pub fn is_summary_file(file_name: &str) -> bool {
    file_name.starts_with("confSummary") && file_name.ends_with(".parquet")
}

/// The configuration ID in a file name like `confSummaryF-1234.parquet`, if any.
pub fn file_name_configuration_id(file_name: &str) -> Option<u64> {
    let stem = file_name.strip_suffix(".parquet")?;
    let (_, id) = stem.rsplit_once('-')?;
    id.parse().ok()
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::Arc;

    use parquet::basic::Compression;
    use parquet::data_type::{ByteArray, ByteArrayType, Int32Type};
    use parquet::file::properties::WriterProperties;
    use parquet::file::writer::SerializedFileWriter;
    use parquet::schema::parser::parse_message_type;

    use super::*;

    /// A Parquet file like those written by jaeger, with only a few of the columns.
    pub fn parquet_file(observatory: &[Option<&str>], configuration_id: &[Option<i32>]) -> Bytes {
        let schema = parse_message_type(
            "message schema {
                REQUIRED INT32 positionerId;
                OPTIONAL BYTE_ARRAY observatory (STRING);
                OPTIONAL INT32 configuration_id;
            }",
        )
        .unwrap();
        let properties = WriterProperties::builder()
            .set_compression(Compression::ZSTD(Default::default()))
            .build();
        let mut out = Vec::new();
        let mut writer =
            SerializedFileWriter::new(&mut out, Arc::new(schema), Arc::new(properties)).unwrap();
        let mut row_group = writer.next_row_group().unwrap();

        let ids: Vec<i32> = (0..observatory.len() as i32).collect();
        let mut column = row_group.next_column().unwrap().unwrap();
        column
            .typed::<Int32Type>()
            .write_batch(&ids, None, None)
            .unwrap();
        column.close().unwrap();

        let levels: Vec<i16> = observatory.iter().map(|v| i16::from(v.is_some())).collect();
        let values: Vec<ByteArray> = observatory.iter().flatten().map(|&v| v.into()).collect();
        let mut column = row_group.next_column().unwrap().unwrap();
        column
            .typed::<ByteArrayType>()
            .write_batch(&values, Some(&levels), None)
            .unwrap();
        column.close().unwrap();

        let levels: Vec<i16> = configuration_id
            .iter()
            .map(|v| i16::from(v.is_some()))
            .collect();
        let values: Vec<i32> = configuration_id.iter().flatten().copied().collect();
        let mut column = row_group.next_column().unwrap().unwrap();
        column
            .typed::<Int32Type>()
            .write_batch(&values, Some(&levels), None)
            .unwrap();
        column.close().unwrap();

        row_group.close().unwrap();
        writer.close().unwrap();
        Bytes::from(out)
    }

    #[test]
    fn read() {
        let data = parquet_file(
            &[Some("APO"), None, Some("APO")],
            &[Some(12345), Some(12345), None],
        );
        assert_eq!(
            Summary::read(data).unwrap(),
            Summary {
                observatory: Observatory::Apo,
                configuration_id: 12345
            }
        );
    }

    #[test]
    fn read_errors() {
        let error = |data| Summary::read(data).unwrap_err().to_string();
        assert!(error(Bytes::from_static(b"not parquet")).contains("not a valid Parquet"));
        assert!(
            error(parquet_file(
                &[Some("APO"), Some("LCO")],
                &[Some(1), Some(1)]
            ))
            .contains("not the same")
        );
        assert!(error(parquet_file(&[None], &[Some(1)])).contains("observatory is null"));
        assert!(error(parquet_file(&[], &[])).contains("no rows"));
        assert!(error(parquet_file(&[Some("XYZ")], &[Some(1)])).contains("unknown observatory"));
        assert!(error(parquet_file(&[Some("LCO")], &[Some(-1)])).contains("invalid"));
    }

    #[test]
    fn paths() {
        // As in sdsscore: apo/summary_files/000XXX/0001XX/confSummary-100.par.
        let summary = Summary {
            observatory: Observatory::Apo,
            configuration_id: 100,
        };
        assert_eq!(
            summary.path("confSummary-100.parquet"),
            "summary_files/apo/000XXX/0001XX/confSummary-100.parquet"
        );
        let summary = Summary {
            observatory: Observatory::Lco,
            configuration_id: 10029123,
        };
        assert_eq!(
            summary.path("confSummaryF-10029123.parquet"),
            "summary_files/lco/10029XXX/100291XX/confSummaryF-10029123.parquet"
        );
    }

    #[test]
    fn file_names() {
        assert!(is_summary_file("confSummary-1.parquet"));
        assert!(is_summary_file("confSummaryF-1.parquet"));
        assert!(!is_summary_file(".confSummary-1.parquet.tmp"));
        assert!(!is_summary_file("confSummary-1.par"));
        assert!(!is_summary_file("other.parquet"));
        assert_eq!(
            file_name_configuration_id("confSummaryF-1234.parquet"),
            Some(1234)
        );
        assert_eq!(
            file_name_configuration_id("confSummary.parquet"),
            None
        );
    }
}
