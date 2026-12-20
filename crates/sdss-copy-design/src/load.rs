//! Reading a design and the new assignments of its fibres from a Parquet file written with
//! `--output`, for `--input`.

use std::collections::{BTreeSet, HashMap};
use std::fs::File;
use std::path::Path;

use anyhow::{Context, bail};
use parquet::file::reader::{FileReader, SerializedFileReader};
use parquet::record::Field;

use crate::db::{CartonToTarget, Design};
use crate::model::{Category, Fibre, NewAssignment, Outcome, Status};
use crate::report::COLUMNS;

/// Reads the design and its fibres. Fails if a column is missing, if the file has no rows
/// or more than one design, or if a row is not valid.
pub fn read_parquet(path: &Path) -> anyhow::Result<(Design, Vec<Outcome>)> {
    let file = File::open(path).with_context(|| format!("failed to open {}", path.display()))?;
    let reader = SerializedFileReader::new(file).with_context(|| {
        format!(
            "failed to read {} as a Parquet file",
            path.display()
        )
    })?;

    let names: BTreeSet<String> = reader
        .metadata()
        .file_metadata()
        .schema_descr()
        .columns()
        .iter()
        .map(|column| column.name().to_owned())
        .collect();
    let missing: Vec<&str> = COLUMNS
        .iter()
        .copied()
        .filter(|name| !names.contains(*name))
        .collect();
    if !missing.is_empty() {
        bail!(
            "{} is missing the columns {}",
            path.display(),
            missing.join(", ")
        );
    }

    let mut design: Option<Design> = None;
    let mut outcomes = Vec::new();
    let rows = reader
        .get_row_iter(None)
        .with_context(|| format!("failed to read the rows of {}", path.display()))?;
    for (i, row) in rows.enumerate() {
        let row = row.with_context(|| {
            format!(
                "failed to read row {} of {}",
                i + 1,
                path.display()
            )
        })?;
        let fields = Fields(
            row.get_column_iter()
                .map(|(n, f)| (n.as_str(), f))
                .collect(),
        );
        let (row_design, outcome) = fields
            .parse()
            .with_context(|| format!("invalid row {} of {}", i + 1, path.display()))?;
        match &design {
            None => design = Some(row_design),
            Some(design) if *design == row_design => {}
            Some(design) => bail!(
                "{} has several designs (row {} has {row_design:?}, the first one {design:?})",
                path.display(),
                i + 1
            ),
        }
        outcomes.push(outcome);
    }
    let Some(design) = design else {
        bail!("{} has no rows", path.display());
    };

    let mut pks = BTreeSet::new();
    if let Some(outcome) = outcomes
        .iter()
        .find(|outcome| !pks.insert(outcome.fibre.assignment_pk))
    {
        bail!(
            "{} has assignment_pk {} more than once",
            path.display(),
            outcome.fibre.assignment_pk
        );
    }
    Ok((design, outcomes))
}

/// The fields of a row, by column name.
struct Fields<'a>(HashMap<&'a str, &'a Field>);

impl Fields<'_> {
    fn field(&self, name: &str) -> &Field {
        // The columns are checked before reading the rows.
        self.0.get(name).copied().unwrap_or(&Field::Null)
    }

    fn opt_i64(&self, name: &str) -> anyhow::Result<Option<i64>> {
        Ok(match self.field(name) {
            Field::Null => None,
            Field::Byte(v) => Some(i64::from(*v)),
            Field::Short(v) => Some(i64::from(*v)),
            Field::Int(v) => Some(i64::from(*v)),
            Field::Long(v) => Some(*v),
            Field::UByte(v) => Some(i64::from(*v)),
            Field::UShort(v) => Some(i64::from(*v)),
            Field::UInt(v) => Some(i64::from(*v)),
            Field::ULong(v) => {
                Some(i64::try_from(*v).with_context(|| format!("{name} is too large: {v}"))?)
            }
            other => bail!("{name} must be an integer, not {other}"),
        })
    }

    fn opt_f64(&self, name: &str) -> anyhow::Result<Option<f64>> {
        Ok(match self.field(name) {
            Field::Null => None,
            Field::Float(v) => Some(f64::from(*v)),
            Field::Double(v) => Some(*v),
            other => bail!("{name} must be a floating point number, not {other}"),
        })
    }

    fn opt_str(&self, name: &str) -> anyhow::Result<Option<String>> {
        Ok(match self.field(name) {
            Field::Null => None,
            Field::Str(v) => Some(v.clone()),
            other => bail!("{name} must be a string, not {other}"),
        })
    }

    fn i64(&self, name: &str) -> anyhow::Result<i64> {
        self.opt_i64(name)?
            .with_context(|| format!("{name} is null"))
    }

    fn str(&self, name: &str) -> anyhow::Result<String> {
        self.opt_str(name)?
            .with_context(|| format!("{name} is null"))
    }

    /// The design and the fibre of the row.
    fn parse(&self) -> anyhow::Result<(Design, Outcome)> {
        let design = Design {
            design_id: self.i64("design_id")?,
            mugatu_version: self.opt_str("mugatu_version")?,
            run_on: self.opt_str("run_on")?,
        };

        let category = self.str("category")?;
        let fibre = Fibre {
            assignment_pk: self.i64("assignment_pk")?,
            design_id: design.design_id,
            holeid: self.str("holeid")?,
            observatory: self.str("observatory")?,
            instrument: self.str("instrument")?,
            catalogid: self.i64("catalogid")?,
            ra: self.opt_f64("ra")?,
            dec: self.opt_f64("dec")?,
            carton: self.str("carton")?,
            category: Category::parse(&category)
                .with_context(|| format!("invalid category {category:?}"))?,
        };

        let status = self.str("status")?;
        let status =
            Status::parse(&status).with_context(|| format!("invalid status {status:?}"))?;
        let new = match status {
            Status::Unassigned => None,
            Status::Matched | Status::Replaced => Some(NewAssignment {
                status,
                c2t: CartonToTarget {
                    pk: self.i64("carton_to_target_pk")?,
                    catalogid: self.i64("new_catalogid")?,
                    instrument: self.str("instrument_c2t")?,
                    carton: self.str("new_carton")?,
                },
                replacement_distance: self.opt_f64("replacement_distance")?,
                hole_pk: self.i64("hole_pk")?,
            }),
        };

        let outcome = Outcome {
            fibre,
            new,
            new_ra: self.opt_f64("new_ra")?,
            new_dec: self.opt_f64("new_dec")?,
            new_distance: self.opt_f64("new_distance")?,
        };
        Ok((design, outcome))
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;
    use crate::report::write_parquet;

    fn temp_path(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "sdss-copy-design-test-{name}-{}.parquet",
            std::process::id()
        ))
    }

    fn design() -> Design {
        Design {
            design_id: 781874,
            mugatu_version: Some("2.2.0".into()),
            run_on: Some("2023-05-01".into()),
        }
    }

    fn outcome(pk: i64, carton: &str, status: Status) -> Outcome {
        let new = (status != Status::Unassigned).then(|| NewAssignment {
            status,
            c2t: CartonToTarget {
                pk: 500 + pk,
                catalogid: 900 + pk,
                instrument: "APOGEE".into(),
                carton: format!("new_{carton}"),
            },
            replacement_distance: (status == Status::Replaced).then_some(0.25),
            hole_pk: 7000 + pk,
        });
        Outcome {
            fibre: Fibre {
                assignment_pk: pk,
                design_id: 781874,
                holeid: format!("R+{pk}C1"),
                observatory: "LCO".into(),
                instrument: "BOSS".into(),
                catalogid: 100 + pk,
                ra: Some(10.0 + pk as f64 / 7.0),
                dec: (pk != 3).then_some(-20.123_456_789),
                carton: carton.into(),
                category: Category::from_carton(carton),
            },
            new_ra: new.as_ref().map(|_| 10.5),
            new_dec: new.as_ref().map(|_| -20.5),
            new_distance: new.as_ref().map(|_| 1.0 / 3.0),
            new,
        }
    }

    #[test]
    fn round_trip() {
        let outcomes = vec![
            outcome(1, "mwm_science", Status::Matched),
            outcome(2, "ops_sky_boss", Status::Replaced),
            outcome(3, "ops_std_boss", Status::Unassigned),
        ];
        let path = temp_path("round-trip");
        write_parquet(File::create(&path).unwrap(), &design(), &outcomes).unwrap();
        let read = read_parquet(&path);
        std::fs::remove_file(&path).unwrap();
        assert_eq!(read.unwrap(), (design(), outcomes));
    }

    #[test]
    fn invalid_files() {
        let path = temp_path("not-parquet");
        File::create(&path)
            .unwrap()
            .write_all(b"design_id,status\n1,matched\n")
            .unwrap();
        let err = read_parquet(&path).unwrap_err();
        std::fs::remove_file(&path).unwrap();
        assert!(
            format!("{err:#}").contains("as a Parquet file"),
            "{err:#}"
        );

        // An assigned fibre without its carton_to_target entry.
        let (long, text, matched) = (
            Field::Long(1),
            Field::Str("x".into()),
            Field::Str("matched".into()),
        );
        let science = Field::Str("science".into());
        let mut fields: HashMap<&str, &Field> = HashMap::new();
        for name in ["design_id", "assignment_pk", "catalogid"] {
            fields.insert(name, &long);
        }
        for name in ["holeid", "observatory", "instrument", "carton"] {
            fields.insert(name, &text);
        }
        fields.insert("category", &science);
        fields.insert("status", &matched);
        let err = Fields(fields).parse().unwrap_err();
        assert_eq!(err.to_string(), "carton_to_target_pk is null");

        // Two designs.
        let mut other = outcome(2, "mwm_science", Status::Matched);
        other.fibre.design_id = 1;
        let outcomes = [outcome(1, "mwm_science", Status::Matched), other];
        let path = temp_path("two-designs");
        write_parquet(File::create(&path).unwrap(), &design(), &outcomes).unwrap();
        let err = read_parquet(&path).unwrap_err();
        std::fs::remove_file(&path).unwrap();
        assert!(
            err.to_string().contains("several designs"),
            "{err}"
        );

        // No rows.
        let path = temp_path("empty");
        write_parquet(File::create(&path).unwrap(), &design(), &[]).unwrap();
        let err = read_parquet(&path).unwrap_err();
        std::fs::remove_file(&path).unwrap();
        assert!(err.to_string().contains("has no rows"), "{err}");
    }

    #[test]
    fn integer_widths() {
        let int = Field::Int(5);
        let ulong = Field::ULong(u64::MAX);
        let text = Field::Str("x".into());
        let fields = Fields(HashMap::from([
            ("a", &int),
            ("b", &ulong),
            ("c", &text),
        ]));
        assert_eq!(fields.opt_i64("a").unwrap(), Some(5));
        assert!(fields.opt_i64("b").is_err());
        assert!(fields.opt_i64("c").is_err());
        assert_eq!(fields.opt_i64("missing").unwrap(), None);
    }
}
