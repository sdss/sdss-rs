//! Summary of the copy and the Parquet file with the fibres.

use std::collections::BTreeMap;
use std::io::Write;
use std::sync::Arc;

use anyhow::bail;
use parquet::basic::{Compression, LogicalType, Repetition, Type as PhysicalType};
use parquet::data_type::{ByteArray, ByteArrayType, DataType, DoubleType, Int64Type};
use parquet::file::properties::WriterProperties;
use parquet::file::writer::{SerializedColumnWriter, SerializedFileWriter};
use parquet::schema::types::Type;

use crate::db::Design;
use crate::model::{Category, NewAssignment, Outcome, Status};
use crate::table::Table;

/// Number of fibres in each status.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    pub fibres: usize,
    pub matched: usize,
    pub replaced: usize,
    pub unassigned: usize,
}

impl Counts {
    fn add(&mut self, status: Status) {
        self.fibres += 1;
        match status {
            Status::Matched => self.matched += 1,
            Status::Replaced => self.replaced += 1,
            Status::Unassigned => self.unassigned += 1,
        }
    }

    fn merge(&mut self, other: &Self) {
        self.fibres += other.fibres;
        self.matched += other.matched;
        self.replaced += other.replaced;
        self.unassigned += other.unassigned;
    }

    fn cells(&self) -> [String; 4] {
        [self.fibres, self.matched, self.replaced, self.unassigned].map(|n| n.to_string())
    }
}

/// Counts by category.
pub fn counts_by_category(outcomes: &[Outcome]) -> BTreeMap<Category, Counts> {
    let mut counts: BTreeMap<Category, Counts> = BTreeMap::new();
    for outcome in outcomes {
        counts
            .entry(outcome.fibre.category)
            .or_default()
            .add(outcome.status());
    }
    counts
}

/// A table with the counts of each category, and their total.
pub fn summary_table(design_id: i64, outcomes: &[Outcome]) -> Table {
    let mut table = Table::new(
        format!("Fibre summary of design {design_id}"),
        &[
            "category",
            "n_fibres",
            "n_matched",
            "n_replaced",
            "n_unassigned",
        ],
    )
    .align_counts();

    let mut total = Counts::default();
    for (category, counts) in counts_by_category(outcomes) {
        total.merge(&counts);
        let mut row = vec![category.to_string()];
        row.extend(counts.cells());
        table.add_row(row);
    }
    table.end_section();
    let mut row = vec!["total".to_owned()];
    row.extend(total.cells());
    table.add_row(row);
    table
}

/// Logs the summary table.
pub fn log_summary(design_id: i64, outcomes: &[Outcome]) {
    log::info!("\n{}", summary_table(design_id, outcomes));
}

/// The values of a column of the output file. `None` is a null.
enum Values {
    Int64(Vec<Option<i64>>),
    Double(Vec<Option<f64>>),
    Text(Vec<Option<String>>),
}

/// A column of the output file.
struct Column {
    name: &'static str,
    /// Whether the column can't contain nulls.
    required: bool,
    values: Values,
}

impl Column {
    fn new<T>(
        name: &'static str,
        required: bool,
        outcomes: &[Outcome],
        value: impl Fn(&Outcome) -> Option<T>,
        values: impl Fn(Vec<Option<T>>) -> Values,
    ) -> Self {
        Self {
            name,
            required,
            values: values(outcomes.iter().map(value).collect()),
        }
    }

    fn parquet_type(&self) -> parquet::errors::Result<Type> {
        let (physical, logical) = match self.values {
            Values::Int64(_) => (PhysicalType::INT64, None),
            Values::Double(_) => (PhysicalType::DOUBLE, None),
            Values::Text(_) => (
                PhysicalType::BYTE_ARRAY,
                Some(LogicalType::String),
            ),
        };
        let repetition = if self.required {
            Repetition::REQUIRED
        } else {
            Repetition::OPTIONAL
        };
        Type::primitive_type_builder(self.name, physical)
            .with_repetition(repetition)
            .with_logical_type(logical)
            .build()
    }
}

/// The names of the columns of the output file, in order. A file with these columns can be
/// loaded with `--input`.
pub const COLUMNS: &[&str] = &[
    "design_id",
    "mugatu_version",
    "run_on",
    "assignment_pk",
    "holeid",
    "observatory",
    "instrument",
    "category",
    "catalogid",
    "carton",
    "ra",
    "dec",
    "status",
    "new_catalogid",
    "carton_to_target_pk",
    "new_carton",
    "instrument_c2t",
    "hole_pk",
    "replacement_distance",
    "new_ra",
    "new_dec",
    "new_distance",
];

/// The columns of the output file: one row per fibre of the original design, with the
/// design (repeated in each row) and the new assignment of the fibre (the same for all the
/// copies).
fn columns(design: &Design, outcomes: &[Outcome]) -> Vec<Column> {
    fn text(value: &str) -> Option<String> {
        Some(value.to_owned())
    }
    fn new(outcome: &Outcome) -> Option<&NewAssignment> {
        outcome.new.as_ref()
    }
    use Values::{Double, Int64, Text};
    vec![
        Column::new(
            "design_id",
            true,
            outcomes,
            |o| Some(o.fibre.design_id),
            Int64,
        ),
        Column::new(
            "mugatu_version",
            false,
            outcomes,
            |_: &Outcome| design.mugatu_version.clone(),
            Text,
        ),
        Column::new(
            "run_on",
            false,
            outcomes,
            |_: &Outcome| design.run_on.clone(),
            Text,
        ),
        Column::new(
            "assignment_pk",
            true,
            outcomes,
            |o| Some(o.fibre.assignment_pk),
            Int64,
        ),
        Column::new(
            "holeid",
            true,
            outcomes,
            |o| text(&o.fibre.holeid),
            Text,
        ),
        Column::new(
            "observatory",
            true,
            outcomes,
            |o| text(&o.fibre.observatory),
            Text,
        ),
        Column::new(
            "instrument",
            true,
            outcomes,
            |o| text(&o.fibre.instrument),
            Text,
        ),
        Column::new(
            "category",
            true,
            outcomes,
            |o| text(o.fibre.category.as_str()),
            Text,
        ),
        Column::new(
            "catalogid",
            true,
            outcomes,
            |o| Some(o.fibre.catalogid),
            Int64,
        ),
        Column::new(
            "carton",
            true,
            outcomes,
            |o| text(&o.fibre.carton),
            Text,
        ),
        Column::new("ra", false, outcomes, |o| o.fibre.ra, Double),
        Column::new("dec", false, outcomes, |o| o.fibre.dec, Double),
        Column::new(
            "status",
            true,
            outcomes,
            |o| text(o.status().as_str()),
            Text,
        ),
        Column::new(
            "new_catalogid",
            false,
            outcomes,
            |o| new(o).map(|n| n.c2t.catalogid),
            Int64,
        ),
        Column::new(
            "carton_to_target_pk",
            false,
            outcomes,
            |o| new(o).map(|n| n.c2t.pk),
            Int64,
        ),
        Column::new(
            "new_carton",
            false,
            outcomes,
            |o| new(o).map(|n| n.c2t.carton.clone()),
            Text,
        ),
        Column::new(
            "instrument_c2t",
            false,
            outcomes,
            |o| new(o).map(|n| n.c2t.instrument.clone()),
            Text,
        ),
        Column::new(
            "hole_pk",
            false,
            outcomes,
            |o| new(o).map(|n| n.hole_pk),
            Int64,
        ),
        Column::new(
            "replacement_distance",
            false,
            outcomes,
            |o| new(o).and_then(|n| n.replacement_distance),
            Double,
        ),
        Column::new("new_ra", false, outcomes, |o| o.new_ra, Double),
        Column::new("new_dec", false, outcomes, |o| o.new_dec, Double),
        Column::new(
            "new_distance",
            false,
            outcomes,
            |o| o.new_distance,
            Double,
        ),
    ]
}

/// Writes the values of a column, with definition levels (1 for a value, 0 for a null)
/// if the column is optional.
fn write_values<T: DataType>(
    writer: &mut SerializedColumnWriter<'_>,
    values: Vec<Option<T::T>>,
    required: bool,
) -> parquet::errors::Result<()> {
    let levels: Vec<i16> = values.iter().map(|v| i16::from(v.is_some())).collect();
    let present: Vec<T::T> = values.into_iter().flatten().collect();
    let levels = (!required).then_some(levels.as_slice());
    writer.typed::<T>().write_batch(&present, levels, None)?;
    Ok(())
}

/// Writes a Parquet file (Snappy-compressed, in a single row group) with one row per
/// fibre and its new assignment. Missing values are nulls.
pub fn write_parquet<W: Write + Send>(
    out: W,
    design: &Design,
    outcomes: &[Outcome],
) -> anyhow::Result<()> {
    let columns = columns(design, outcomes);
    debug_assert!(columns.iter().map(|c| c.name).eq(COLUMNS.iter().copied()));
    let fields = columns
        .iter()
        .map(|column| column.parquet_type().map(Arc::new))
        .collect::<parquet::errors::Result<Vec<_>>>()?;
    let schema = Type::group_type_builder("schema")
        .with_fields(fields)
        .build()?;
    let properties = WriterProperties::builder()
        .set_compression(Compression::SNAPPY)
        .set_created_by(format!(
            "sdss-copy-design v{}",
            env!("CARGO_PKG_VERSION")
        ))
        .build();
    let mut writer = SerializedFileWriter::new(out, Arc::new(schema), Arc::new(properties))?;

    let mut row_group = writer.next_row_group()?;
    for column in columns {
        let Some(mut column_writer) = row_group.next_column()? else {
            bail!("no Parquet column writer for {}", column.name);
        };
        match column.values {
            Values::Int64(values) => {
                write_values::<Int64Type>(&mut column_writer, values, column.required)?;
            }
            Values::Double(values) => {
                write_values::<DoubleType>(&mut column_writer, values, column.required)?;
            }
            Values::Text(values) => {
                let values = values
                    .into_iter()
                    .map(|v| v.map(|s| ByteArray::from(s.into_bytes())))
                    .collect();
                write_values::<ByteArrayType>(&mut column_writer, values, column.required)?;
            }
        }
        column_writer.close()?;
    }
    row_group.close()?;
    writer.close()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::CartonToTarget;
    use crate::model::Fibre;

    fn outcome(pk: i64, design_id: i64, carton: &str, status: Status) -> Outcome {
        let new = (status != Status::Unassigned).then(|| NewAssignment {
            status,
            c2t: CartonToTarget {
                pk: 500 + pk,
                catalogid: 900 + pk,
                instrument: "BOSS".into(),
                carton: "new,carton".into(),
            },
            replacement_distance: (status == Status::Replaced).then_some(1.5),
            hole_pk: 7,
        });
        Outcome {
            fibre: Fibre {
                assignment_pk: pk,
                design_id,
                holeid: "R0C1".into(),
                observatory: "APO".into(),
                instrument: "BOSS".into(),
                catalogid: 100 + pk,
                ra: Some(10.5),
                dec: Some(-20.25),
                carton: carton.into(),
                category: Category::from_carton(carton),
            },
            new,
            new_ra: None,
            new_dec: None,
            new_distance: None,
        }
    }

    fn outcomes() -> Vec<Outcome> {
        vec![
            outcome(1, 1001, "science", Status::Matched),
            outcome(2, 1001, "ops_sky_boss", Status::Replaced),
            outcome(3, 1001, "science", Status::Unassigned),
            outcome(4, 1002, "ops_std_boss", Status::Matched),
        ]
    }

    #[test]
    fn counts() {
        let by_category = counts_by_category(&outcomes());
        assert_eq!(
            by_category[&Category::Science],
            Counts {
                fibres: 2,
                matched: 1,
                replaced: 0,
                unassigned: 1
            }
        );
        assert_eq!(
            by_category.keys().copied().collect::<Vec<_>>(),
            [Category::Science, Category::Standard, Category::Sky]
        );
    }

    #[test]
    fn summary() {
        let table = summary_table(1001, &outcomes()).to_string();
        let lines: Vec<&str> = table.lines().collect();
        assert_eq!(lines[0], "Fibre summary of design 1001");
        // Header, rule, 3 categories, rule, total.
        assert_eq!(lines.len(), 1 + 2 + 3 + 2);
        assert!(lines[3].starts_with("science "));
        assert_eq!(
            lines[7],
            "total    |        4 |         2 |          1 |            1"
        );
    }

    #[test]
    fn parquet() {
        use parquet::file::reader::{FileReader, SerializedFileReader};
        use parquet::record::Field;

        let path = std::env::temp_dir().join(format!(
            "sdss-copy-design-test-report-{}.parquet",
            std::process::id()
        ));
        let file = std::fs::File::create(&path).unwrap();
        let design = Design {
            design_id: 1001,
            mugatu_version: Some("1.2.3".into()),
            run_on: None,
        };
        write_parquet(file, &design, &outcomes()[..3]).unwrap();

        let reader = SerializedFileReader::new(std::fs::File::open(&path).unwrap()).unwrap();
        let rows: Vec<Vec<(String, Field)>> = reader
            .get_row_iter(None)
            .unwrap()
            .map(|row| {
                row.unwrap()
                    .get_column_iter()
                    .map(|(name, field)| (name.clone(), field.clone()))
                    .collect()
            })
            .collect();
        std::fs::remove_file(&path).unwrap();

        assert_eq!(rows.len(), 3);
        let names: Vec<&str> = rows[0].iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(names, COLUMNS);
        let get = |row: usize, name: &str| {
            rows[row]
                .iter()
                .find(|(n, _)| n == name)
                .map(|(_, field)| field.clone())
                .unwrap()
        };
        assert_eq!(get(0, "design_id"), Field::Long(1001));
        assert_eq!(
            get(2, "mugatu_version"),
            Field::Str("1.2.3".into())
        );
        assert_eq!(get(2, "run_on"), Field::Null);
        assert_eq!(get(0, "holeid"), Field::Str("R0C1".into()));
        assert_eq!(get(0, "ra"), Field::Double(10.5));
        assert_eq!(get(0, "status"), Field::Str("matched".into()));
        assert_eq!(
            get(0, "new_carton"),
            Field::Str("new,carton".into())
        );
        assert_eq!(get(0, "carton_to_target_pk"), Field::Long(501));
        assert_eq!(get(0, "replacement_distance"), Field::Null);
        assert_eq!(get(0, "new_ra"), Field::Null);
        assert_eq!(get(1, "category"), Field::Str("sky".into()));
        assert_eq!(get(1, "replacement_distance"), Field::Double(1.5));
        assert_eq!(get(2, "status"), Field::Str("unassigned".into()));
        assert_eq!(get(2, "new_catalogid"), Field::Null);
        assert_eq!(get(2, "hole_pk"), Field::Null);
    }
}
