//! Writing a structure and the header to a Parquet file.
//!
//! The columns are the header keywords, with the same value in all the rows, followed by
//! the columns of the structure. Arrays are lists. All the columns, and the elements of the
//! lists, are nullable, so that the schema does not depend on the values replaced with
//! nulls.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::Write;
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, bail};
use parquet::basic::{
    Compression, ConvertedType, IntType, LogicalType, Repetition, Type as PhysicalType, ZstdLevel,
};
use parquet::data_type::{
    ByteArray, ByteArrayType, DataType, DoubleType, FloatType, Int32Type, Int64Type,
};
use parquet::file::properties::WriterProperties;
use parquet::file::writer::{SerializedFileWriter, SerializedRowGroupWriter};
use parquet::schema::types::{Type, TypePtr};

use crate::yanny::{Keyword, Table, Values};

/// How the columns are written.
#[derive(Debug, Clone)]
pub struct Options {
    /// Add the name of the structure to the names of its columns.
    pub structure_name: bool,
    /// Keep the case of the names, instead of converting them to lowercase.
    pub keep_case: bool,
    /// Write all the header keywords as strings.
    pub header_as_strings: bool,
    /// Values to replace with nulls.
    pub nulls: Vec<NullValue>,
}

/// A value to replace with nulls.
#[derive(Debug, Clone, PartialEq)]
pub struct NullValue {
    text: String,
    /// The value as an integer, if it is one (including, for example, `-999.0`).
    integer: Option<i64>,
    float: Option<f64>,
}

impl NullValue {
    pub fn new(text: &str) -> Self {
        let float: Option<f64> = text.parse().ok();
        // Only convert floats that represent integers exactly.
        let exact = |value: &f64| value.fract() == 0.0 && value.abs() <= 2f64.powi(53);
        Self {
            text: text.to_owned(),
            integer: text
                .parse()
                .ok()
                .or_else(|| float.filter(exact).map(|value| value as i64)),
            float,
        }
    }

    fn matches_integer(&self, value: i64) -> bool {
        self.integer == Some(value)
    }

    fn matches_float(&self, value: f64) -> bool {
        self.float
            .is_some_and(|null| null == value || (null.is_nan() && value.is_nan()))
    }

    /// Compares with single precision, so that values like `0.1` match.
    fn matches_single(&self, value: f32) -> bool {
        self.float
            .is_some_and(|null| null as f32 == value || (null.is_nan() && value.is_nan()))
    }
}

/// A column of the output file.
struct OutputColumn<'a> {
    name: String,
    values: &'a Values,
    lengths: Option<&'a [usize]>,
}

/// The value of a header keyword: an integer (64 bits) or a float (64 bits) if it can be
/// read as one without losing information, or a string.
fn header_value(keyword: &Keyword, as_string: bool) -> Values {
    let value = keyword.value.as_str();
    let string = || Values::String(vec![value.to_owned()]);

    let digits = value.trim_start_matches(['+', '-']);
    let is_integer = !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit());
    // Values like 0012 are identifiers, not numbers.
    let zero_padded =
        digits.starts_with('0') && digits.as_bytes().get(1).is_some_and(u8::is_ascii_digit);
    if as_string || keyword.quoted || zero_padded {
        return string();
    }
    if is_integer {
        // Do not convert integers that do not fit in 64 bits to floats.
        return value
            .parse()
            .map_or_else(|_| string(), |value| Values::Long(vec![value]));
    }
    value
        .parse()
        .map_or_else(|_| string(), |value| Values::Double(vec![value]))
}

/// Repeats the only value of a header keyword in `n_rows` rows.
fn repeat(value: &Values, n_rows: usize) -> Values {
    match value {
        Values::Short(v) => Values::Short(v.repeat(n_rows)),
        Values::Int(v) => Values::Int(v.repeat(n_rows)),
        Values::Long(v) => Values::Long(v.repeat(n_rows)),
        Values::Float(v) => Values::Float(v.repeat(n_rows)),
        Values::Double(v) => Values::Double(v.repeat(n_rows)),
        Values::String(v) => Values::String(vec![v[0].clone(); n_rows]),
    }
}

impl OutputColumn<'_> {
    /// The Parquet type of the column.
    fn schema(&self) -> anyhow::Result<TypePtr> {
        let name = if self.lengths.is_some() {
            "element"
        } else {
            &self.name
        };
        let physical = match self.values {
            Values::Short(_) | Values::Int(_) => PhysicalType::INT32,
            Values::Long(_) => PhysicalType::INT64,
            Values::Float(_) => PhysicalType::FLOAT,
            Values::Double(_) => PhysicalType::DOUBLE,
            Values::String(_) => PhysicalType::BYTE_ARRAY,
        };
        let logical = match self.values {
            Values::Short(_) => Some(LogicalType::Integer(IntType {
                bit_width: 16,
                is_signed: true,
            })),
            Values::String(_) => Some(LogicalType::String),
            _ => None,
        };
        let element = Type::primitive_type_builder(name, physical)
            .with_repetition(Repetition::OPTIONAL)
            .with_logical_type(logical)
            .build()?;
        if self.lengths.is_none() {
            return Ok(Arc::new(element));
        }
        let list = Type::group_type_builder("list")
            .with_repetition(Repetition::REPEATED)
            .with_fields(vec![Arc::new(element)])
            .build()?;
        let column = Type::group_type_builder(&self.name)
            .with_repetition(Repetition::OPTIONAL)
            .with_logical_type(Some(LogicalType::List))
            .with_converted_type(ConvertedType::LIST)
            .with_fields(vec![Arc::new(list)])
            .build()?;
        Ok(Arc::new(column))
    }

    /// The definition and repetition levels, given whether each value is null. Columns that
    /// are not arrays do not have repetition levels.
    fn levels(&self, is_null: &[bool]) -> (Vec<i16>, Option<Vec<i16>>) {
        let Some(lengths) = self.lengths else {
            return (
                is_null.iter().map(|&null| i16::from(!null)).collect(),
                None,
            );
        };
        // For lists: 1 is an empty list, 2 a null element, and 3 an element with a value.
        let mut definition = Vec::new();
        let mut repetition = Vec::new();
        let mut elements = is_null.iter();
        for &length in lengths {
            if length == 0 {
                definition.push(1);
                repetition.push(0);
            }
            for (index, &null) in elements.by_ref().take(length).enumerate() {
                definition.push(if null { 2 } else { 3 });
                repetition.push(i16::from(index > 0));
            }
        }
        (definition, Some(repetition))
    }

    fn write<W: Write + Send>(
        &self,
        group: &mut SerializedRowGroupWriter<'_, W>,
        nulls: &[NullValue],
    ) -> anyhow::Result<()> {
        let any = |matches: &dyn Fn(&NullValue) -> bool| nulls.iter().any(matches);
        match self.values {
            Values::Short(values) => self.write_values::<Int32Type, _, W>(
                group,
                values,
                |&v| any(&|null| null.matches_integer(v.into())),
                |&v| v.into(),
            ),
            Values::Int(values) => self.write_values::<Int32Type, _, W>(
                group,
                values,
                |&v| any(&|null| null.matches_integer(v.into())),
                |&v| v,
            ),
            Values::Long(values) => self.write_values::<Int64Type, _, W>(
                group,
                values,
                |&v| any(&|null| null.matches_integer(v)),
                |&v| v,
            ),
            Values::Float(values) => self.write_values::<FloatType, _, W>(
                group,
                values,
                |&v| any(&|null| null.matches_single(v)),
                |&v| v,
            ),
            Values::Double(values) => self.write_values::<DoubleType, _, W>(
                group,
                values,
                |&v| any(&|null| null.matches_float(v)),
                |&v| v,
            ),
            Values::String(values) => self.write_values::<ByteArrayType, _, W>(
                group,
                values,
                |v| any(&|null| null.text == *v),
                |v| ByteArray::from(v.as_str()),
            ),
        }
    }

    /// Writes the values, converted to the type of the Parquet column, except the nulls.
    fn write_values<T: DataType, V, W: Write + Send>(
        &self,
        group: &mut SerializedRowGroupWriter<'_, W>,
        values: &[V],
        is_null: impl Fn(&V) -> bool,
        convert: impl Fn(&V) -> T::T,
    ) -> anyhow::Result<()> {
        let is_null: Vec<_> = values.iter().map(is_null).collect();
        let (definition, repetition) = self.levels(&is_null);
        let values: Vec<_> = values
            .iter()
            .zip(&is_null)
            .filter(|(_, null)| !**null)
            .map(|(value, _)| convert(value))
            .collect();
        let mut writer = group
            .next_column()?
            .context("the schema has fewer columns than the data")?;
        writer
            .typed::<T>()
            .write_batch(&values, Some(&definition), repetition.as_deref())?;
        writer.close()?;
        Ok(())
    }
}

impl Options {
    /// The name of a column in the output file. `structure` is the name of its structure,
    /// or `None` for the header keywords.
    fn column_name(&self, structure: Option<&str>, name: &str) -> String {
        let name = match structure {
            Some(structure) if self.structure_name => format!("{structure}_{name}"),
            _ => name.to_owned(),
        };
        if self.keep_case {
            name
        } else {
            name.to_lowercase()
        }
    }
}

/// The columns of the output file: the header keywords, given with their values in all the
/// rows, and the columns of the structure. Fails if two of them have the same name.
fn output_columns<'a>(
    header: &'a [(&'a Keyword, Values)],
    table: Option<&'a Table>,
    options: &Options,
) -> anyhow::Result<Vec<OutputColumn<'a>>> {
    let mut columns = Vec::new();
    // The description of the origin of each column.
    let mut origins: HashMap<String, String> = HashMap::new();
    let mut add = |column: OutputColumn<'a>, origin: String| {
        if let Some(other) = origins.get(&column.name) {
            bail!(
                "{other} and {origin} would both be written as column {:?}",
                column.name
            );
        }
        origins.insert(column.name.clone(), origin);
        columns.push(column);
        Ok(())
    };
    for (keyword, values) in header {
        let column = OutputColumn {
            name: options.column_name(None, &keyword.name),
            values,
            lengths: None,
        };
        add(column, format!("header keyword {}", keyword.name))?;
    }
    if let Some(table) = table {
        for column in &table.columns {
            let output = OutputColumn {
                name: options.column_name(Some(&table.name), &column.name),
                values: &column.values,
                lengths: column.lengths.as_deref(),
            };
            add(
                output,
                format!("column {} of {}", column.name, table.name),
            )?;
        }
    }
    Ok(columns)
}

/// Checks that the header and a structure can be written with some options.
pub fn check(header: &[Keyword], table: Option<&Table>, options: &Options) -> anyhow::Result<()> {
    let empty = |keyword| (keyword, Values::String(Vec::new()));
    let header: Vec<_> = header.iter().map(empty).collect();
    output_columns(&header, table, options).map(|_| ())
}

/// Writes the header and a structure as Parquet. Without a structure, the output has a
/// single row with the header.
fn write_to<W: Write + Send>(
    sink: W,
    header: &[Keyword],
    table: Option<&Table>,
    options: &Options,
) -> anyhow::Result<W> {
    let n_rows = table.map_or(1, |table| table.n_rows);
    let header: Vec<_> = header
        .iter()
        .map(|keyword| {
            let value = header_value(keyword, options.header_as_strings);
            (keyword, repeat(&value, n_rows))
        })
        .collect();
    let columns = output_columns(&header, table, options)?;

    let fields = columns
        .iter()
        .map(OutputColumn::schema)
        .collect::<anyhow::Result<_>>()?;
    let schema = Type::group_type_builder("schema")
        .with_fields(fields)
        .build()?;
    let properties = WriterProperties::builder()
        .set_compression(Compression::ZSTD(ZstdLevel::try_new(3)?))
        .build();
    let mut writer = SerializedFileWriter::new(sink, Arc::new(schema), Arc::new(properties))?;
    if n_rows > 0 {
        let mut group = writer.next_row_group()?;
        for column in &columns {
            column
                .write(&mut group, &options.nulls)
                .with_context(|| format!("failed to write column {:?}", column.name))?;
        }
        group.close()?;
    }
    Ok(writer.into_inner()?)
}

/// Writes the header and a structure to a Parquet file. The file is written with a
/// temporary name and then renamed, so that `path` is never an incomplete file.
pub fn write(
    path: &Path,
    header: &[Keyword],
    table: Option<&Table>,
    options: &Options,
) -> anyhow::Result<()> {
    let file_name = path
        .file_name()
        .with_context(|| format!("{} is not a file name", path.display()))?;
    let temporary = path.with_file_name(format!(
        ".{}.{}.tmp",
        file_name.to_string_lossy(),
        std::process::id()
    ));
    let result = File::create(&temporary)
        .map_err(anyhow::Error::from)
        .and_then(|file| write_to(file, header, table, options))
        .and_then(|file| {
            drop(file);
            Ok(fs::rename(&temporary, path)?)
        });
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result.with_context(|| format!("failed to write {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn infer(value: &str) -> Values {
        let keyword = Keyword {
            name: "key".to_owned(),
            value: value.to_owned(),
            quoted: false,
        };
        header_value(&keyword, false)
    }

    #[test]
    fn null_values() {
        let null = NullValue::new("-999");
        assert!(null.matches_integer(-999) && !null.matches_integer(999));
        assert!(null.matches_float(-999.0) && !null.matches_float(-999.5));
        assert!(NullValue::new("-999.0").matches_integer(-999));
        assert!(!NullValue::new("0.5").matches_integer(0));
        assert!(NullValue::new("0.1").matches_single(0.1));
        // Integers that a float cannot represent.
        assert!(!NullValue::new("9007199254740993").matches_integer(9007199254740992));
        let nan = NullValue::new("nan");
        assert!(nan.matches_float(f64::NAN) && nan.matches_single(f32::NAN));
        assert!(!nan.matches_integer(0) && !nan.matches_float(0.0));
        let empty = NullValue::new("");
        assert!(!empty.matches_integer(0) && !empty.matches_float(0.0));
    }

    #[test]
    fn header_types() {
        for (value, expected) in [("61301", 61301), ("-999", -999), ("0", 0)] {
            assert_eq!(infer(value), Values::Long(vec![expected]));
        }
        for (value, expected) in [("0.5", 0.5), ("-999.0", -999.0), ("1e-3", 1e-3)] {
            assert_eq!(infer(value), Values::Double(vec![expected]));
        }
        assert!(matches!(infer("nan"), Values::Double(v) if v[0].is_nan()));
        for value in [
            "",
            "-",
            "1.2.3",
            "BOSS APOGEE",
            "007",
            "99999999999999999999",
        ] {
            assert_eq!(
                infer(value),
                Values::String(vec![value.to_owned()])
            );
        }
    }

    #[test]
    fn header_strings() {
        let mut keyword = Keyword {
            name: "key".to_owned(),
            value: "12".to_owned(),
            quoted: true,
        };
        let expected = Values::String(vec!["12".to_owned()]);
        assert_eq!(header_value(&keyword, false), expected);
        keyword.quoted = false;
        assert_eq!(header_value(&keyword, true), expected);
    }
}
