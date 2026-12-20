//! Queries to sdss5db and sdss6db.
//!
//! All the columns read are cast to `bigint`, `double precision` or `text`, and all the
//! parameters are cast explicitly, so that the Rust types don't depend on the exact
//! column types of the tables.

use std::collections::{HashMap, HashSet};

use anyhow::Context;
use sdss_db::postgres::types::FromSql;
use sdss_db::postgres::{GenericClient, Row};

use crate::model::{Category, Fibre};

const SDSS5_DESIGN_QUERY: &str = "
SELECT design_id::bigint, to_char(run_on, 'YYYY-MM-DD') AS run_on
FROM targetdb.design
WHERE design_id = ANY($1::bigint[])
ORDER BY design_id";

const SDSS5_ASSIGNMENTS_QUERY: &str = "
SELECT a.pk::bigint AS assignment_pk,
       a.design_id::bigint,
       h.holeid::text,
       obs.label::text AS observatory,
       inst.label::text AS instrument,
       t.catalogid::bigint,
       t.ra::double precision,
       t.dec::double precision,
       c.carton::text
FROM targetdb.assignment a
JOIN targetdb.hole h ON h.pk = a.hole_pk
JOIN targetdb.observatory obs ON obs.pk = h.observatory_pk
JOIN targetdb.instrument inst ON inst.pk = a.instrument_pk
JOIN targetdb.carton_to_target c2t ON c2t.pk = a.carton_to_target_pk
JOIN targetdb.target t ON t.pk = c2t.target_pk
JOIN targetdb.carton c ON c.pk = c2t.carton_pk
WHERE a.design_id = ANY($1::bigint[])
ORDER BY a.design_id, a.pk";

const SDSS6_CATALOGID_MATCH_QUERY: &str = "
SELECT f_old.catalogid::bigint AS catalogid,
       f_new.catalogid::bigint AS new_catalogid,
       MIN(f_old.rank)::integer AS rank
FROM catalogdb.sdss_id_flat f_old
JOIN catalogdb.sdss_id_flat f_new ON f_new.sdss_id = f_old.sdss_id
WHERE f_old.catalogid = ANY($1::bigint[])
  AND f_new.version_id = $2::bigint
GROUP BY f_old.catalogid, f_new.catalogid";

/// Program of the sdss6db cartons whose targets are not assigned to a fibre unless
/// `--allow-bright-neighbours` is passed: the bright neighbours, which are used to avoid
/// bright stars, not to observe them.
pub const EXCLUDED_PROGRAM: &str = "ops_bright";

/// The `carton_to_target` entries of the catalogids, except those without an instrument and
/// those in cartons of the program `$2` (none if NULL).
const SDSS6_C2T_QUERY: &str = "
SELECT c2t.pk::bigint AS carton_to_target_pk,
       c2t.catalogid::bigint AS new_catalogid,
       inst.label::text AS instrument,
       c.carton::text AS new_carton
FROM targetdb.carton_to_target c2t
JOIN targetdb.instrument inst ON inst.pk = c2t.instrument_pk
JOIN targetdb.carton c ON c.pk = c2t.carton_pk
WHERE c2t.catalogid = ANY($1::bigint[])
  AND ($2::text IS NULL OR c.program IS NULL OR c.program <> $2::text)";

/// The targets within a radius of each fibre. The cone search is in a subquery that
/// can't be flattened (`OFFSET 0`), so that it is done with the q3c index of
/// `targetdb.target` for each fibre. The `carton_to_target` entries of the targets are
/// read in another query ([`SDSS6_C2T_QUERY`]): joined in this one, the planner
/// overestimates the number of targets and scans millions of `carton_to_target` rows.
const SDSS6_CONE_QUERY: &str = "
WITH fibres AS (
    SELECT *
    FROM unnest($1::bigint[], $2::double precision[], $3::double precision[])
        AS f(assignment_pk, ra, dec)
)
SELECT f.assignment_pk::bigint,
       t.catalogid::bigint,
       (q3c_dist(f.ra, f.dec, t.ra, t.dec) * 3600.0)::double precision AS distance
FROM fibres f
CROSS JOIN LATERAL (
    SELECT t.catalogid, t.ra, t.dec
    FROM targetdb.target t
    WHERE q3c_join(f.ra, f.dec, t.ra, t.dec, $4::double precision)
    OFFSET 0
) t";

const SDSS6_CATALOG_COORDS_QUERY: &str = "
SELECT catalogid::bigint, ra::double precision, dec::double precision
FROM catalogdb.catalog
WHERE catalogid = ANY($1::bigint[])";

const SDSS6_HOLE_QUERY: &str = "
SELECT h.pk::bigint AS hole_pk, h.holeid::text, obs.label::text AS observatory
FROM targetdb.hole h
JOIN targetdb.observatory obs ON obs.pk = h.observatory_pk";

const INSERT_DESIGNS_SQL: &str = "
INSERT INTO targetdb.design
    (design_id, design_mode_label, run_on, design_version_pk, assignment_hash)
SELECT d.design_id, $4::text, to_date(d.run_on, 'YYYY-MM-DD'), $3::bigint, $5::text::uuid
FROM unnest($1::bigint[], $2::text[]) AS d(design_id, run_on)";

const INSERT_ASSIGNMENTS_SQL: &str = "
INSERT INTO targetdb.assignment (carton_to_target_pk, hole_pk, instrument_pk, design_id)
SELECT * FROM unnest($1::bigint[], $2::bigint[], $3::bigint[], $4::bigint[])";

/// Moves the `design_id` sequence past the largest existing `design_id`. Explicit
/// design_ids do not advance the serial sequence, so future inserts without an explicit
/// `design_id` could collide with the copied designs. `setval` is not transactional and
/// is not undone by a rollback.
const UPDATE_DESIGN_ID_SEQUENCE_SQL: &str = "
SELECT setval(s.seq::regclass, GREATEST(m.max_id, l.last_value))
FROM (SELECT pg_get_serial_sequence('targetdb.design', 'design_id') AS seq) s,
     LATERAL (SELECT MAX(design_id) AS max_id FROM targetdb.design) m,
     LATERAL (SELECT COALESCE(last_value, 1) AS last_value
              FROM pg_sequences
              WHERE schemaname || '.' || sequencename = s.seq) l";

/// Reads a column, with the column name in the error.
fn get<'a, T: FromSql<'a>>(row: &'a Row, column: &str) -> anyhow::Result<T> {
    row.try_get(column)
        .with_context(|| format!("failed to read column {column}"))
}

/// A design in sdss5db.
#[derive(Debug, Clone, PartialEq)]
pub struct Design {
    pub design_id: i64,
    /// `run_on` as text (`YYYY-MM-DD`), cast back to a date on insert.
    pub run_on: Option<String>,
}

pub fn sdss5_designs(
    client: &mut impl GenericClient,
    design_ids: &[i64],
) -> anyhow::Result<Vec<Design>> {
    let rows = client
        .query(SDSS5_DESIGN_QUERY, &[&design_ids])
        .context("failed to read the designs from sdss5db")?;
    rows.iter()
        .map(|row| {
            Ok(Design {
                design_id: get(row, "design_id")?,
                run_on: get(row, "run_on")?,
            })
        })
        .collect()
}

/// The assignments of the designs in sdss5db, ordered by design_id and assignment pk.
pub fn sdss5_assignments(
    client: &mut impl GenericClient,
    design_ids: &[i64],
) -> anyhow::Result<Vec<Fibre>> {
    let rows = client
        .query(SDSS5_ASSIGNMENTS_QUERY, &[&design_ids])
        .context("failed to read the assignments from sdss5db")?;
    rows.iter()
        .map(|row| {
            let carton: String = get(row, "carton")?;
            Ok(Fibre {
                assignment_pk: get(row, "assignment_pk")?,
                design_id: get(row, "design_id")?,
                holeid: get(row, "holeid")?,
                observatory: get(row, "observatory")?,
                instrument: get(row, "instrument")?,
                catalogid: get(row, "catalogid")?,
                ra: get(row, "ra")?,
                dec: get(row, "dec")?,
                category: Category::from_carton(&carton),
                carton,
            })
        })
        .collect()
}

/// The cartons in `cartons` that exist in sdss6db.
pub fn existing_cartons(
    client: &mut impl GenericClient,
    cartons: &[String],
) -> anyhow::Result<HashSet<String>> {
    let rows = client
        .query(
            "SELECT DISTINCT carton::text FROM targetdb.carton WHERE carton = ANY($1::text[])",
            &[&cartons],
        )
        .context("failed to read the cartons from sdss6db")?;
    rows.iter().map(|row| get(row, "carton")).collect()
}

/// The ids of the `catalogdb.version` entries with this plan, ordered.
pub fn catalog_version_ids(
    client: &mut impl GenericClient,
    plan: &str,
) -> anyhow::Result<Vec<i64>> {
    let rows = client
        .query(
            "SELECT id::bigint FROM catalogdb.version WHERE plan = $1::text ORDER BY id",
            &[&plan],
        )
        .context("failed to read catalogdb.version from sdss6db")?;
    rows.iter().map(|row| get(row, "id")).collect()
}

/// An sdss6 catalogid matched to an sdss5 catalogid through a shared `sdss_id`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CatalogidMatch {
    /// The sdss5 catalogid.
    pub catalogid: i64,
    /// The sdss6 catalogid.
    pub new_catalogid: i64,
    /// The `rank` of the sdss5 catalogid in the `sdss_id` (the lowest if they share
    /// several). Rank 1 is the main `sdss_id` of the catalogid.
    pub rank: Option<i32>,
}

/// The sdss6 catalogids of `version_id` with the same `sdss_id` as the sdss5 catalogids.
pub fn catalogid_matches(
    client: &mut impl GenericClient,
    catalogids: &[i64],
    version_id: i64,
) -> anyhow::Result<Vec<CatalogidMatch>> {
    let rows = client
        .query(
            SDSS6_CATALOGID_MATCH_QUERY,
            &[&catalogids, &version_id],
        )
        .context("failed to match the catalogids in sdss6db")?;
    rows.iter()
        .map(|row| {
            Ok(CatalogidMatch {
                catalogid: get(row, "catalogid")?,
                new_catalogid: get(row, "new_catalogid")?,
                rank: get(row, "rank")?,
            })
        })
        .collect()
}

/// A `carton_to_target` entry in sdss6db.
#[derive(Debug, Clone, PartialEq)]
pub struct CartonToTarget {
    pub pk: i64,
    pub catalogid: i64,
    pub instrument: String,
    pub carton: String,
}

/// The `carton_to_target` entries of the catalogids in sdss6db that can be assigned: with
/// an instrument and, unless `allow_bright_neighbours`, not in cartons of the
/// [`EXCLUDED_PROGRAM`].
pub fn carton_to_targets(
    client: &mut impl GenericClient,
    catalogids: &[i64],
    allow_bright_neighbours: bool,
) -> anyhow::Result<Vec<CartonToTarget>> {
    let excluded = (!allow_bright_neighbours).then_some(EXCLUDED_PROGRAM);
    let rows = client
        .query(SDSS6_C2T_QUERY, &[&catalogids, &excluded])
        .context("failed to read the carton_to_target entries from sdss6db")?;
    rows.iter()
        .map(|row| {
            Ok(CartonToTarget {
                pk: get(row, "carton_to_target_pk")?,
                catalogid: get(row, "new_catalogid")?,
                instrument: get(row, "instrument")?,
                carton: get(row, "new_carton")?,
            })
        })
        .collect()
}

/// A target in sdss6db near a fibre, that can replace its target.
#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    pub assignment_pk: i64,
    pub c2t: CartonToTarget,
    /// Distance to the original target, in arcsec.
    pub distance: f64,
    /// 0 if in the carton of the original target, else the position (from 1) of the
    /// carton in the list of cartons.
    pub rank: usize,
}

/// A target within a radius of a fibre.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Nearby {
    pub assignment_pk: i64,
    pub catalogid: i64,
    /// Distance to the original target, in arcsec.
    pub distance: f64,
}

/// The targets within `max_distance` arcsec of each fibre (of any carton).
pub fn nearby_targets(
    client: &mut impl GenericClient,
    fibres: &[&Fibre],
    max_distance: f64,
) -> anyhow::Result<Vec<Nearby>> {
    let pks: Vec<i64> = fibres.iter().map(|f| f.assignment_pk).collect();
    let ras: Vec<Option<f64>> = fibres.iter().map(|f| f.ra).collect();
    let decs: Vec<Option<f64>> = fibres.iter().map(|f| f.dec).collect();
    let radius = max_distance / 3600.0;

    let rows = client
        .query(SDSS6_CONE_QUERY, &[&pks, &ras, &decs, &radius])
        .context("failed to find the targets near the fibres in sdss6db")?;
    rows.iter()
        .map(|row| {
            Ok(Nearby {
                assignment_pk: get(row, "assignment_pk")?,
                catalogid: get(row, "catalogid")?,
                distance: get(row, "distance")?,
            })
        })
        .collect()
}

/// (ra, dec) of each catalogid, in degrees.
pub type Coords = HashMap<i64, (Option<f64>, Option<f64>)>;

/// The `catalogdb.catalog` coordinates of the catalogids.
pub fn catalog_coords(
    client: &mut impl GenericClient,
    catalogids: &[i64],
) -> anyhow::Result<Coords> {
    let rows = client
        .query(SDSS6_CATALOG_COORDS_QUERY, &[&catalogids])
        .context("failed to read the coordinates of the new catalogids")?;
    rows.iter()
        .map(|row| {
            Ok((
                get(row, "catalogid")?,
                (get(row, "ra")?, get(row, "dec")?),
            ))
        })
        .collect()
}

/// The pk of each hole in sdss6db, by (holeid, observatory).
pub fn holes(client: &mut impl GenericClient) -> anyhow::Result<HashMap<(String, String), i64>> {
    let rows = client
        .query(SDSS6_HOLE_QUERY, &[])
        .context("failed to read the holes from sdss6db")?;
    rows.iter()
        .map(|row| {
            Ok((
                (get(row, "holeid")?, get(row, "observatory")?),
                get(row, "hole_pk")?,
            ))
        })
        .collect()
}

/// The design_ids of `design_ids` that already exist in sdss6db.
pub fn existing_design_ids(
    client: &mut impl GenericClient,
    design_ids: &[i64],
) -> anyhow::Result<Vec<i64>> {
    let rows = client
        .query(
            "SELECT design_id::bigint FROM targetdb.design \
             WHERE design_id = ANY($1::bigint[]) ORDER BY design_id",
            &[&design_ids],
        )
        .context("failed to read the designs from sdss6db")?;
    rows.iter().map(|row| get(row, "design_id")).collect()
}

/// The largest design_id in `targetdb.design`, if there are any designs.
pub fn max_design_id(client: &mut impl GenericClient) -> anyhow::Result<Option<i64>> {
    let row = client
        .query_one(
            "SELECT max(design_id)::bigint AS design_id FROM targetdb.design",
            &[],
        )
        .context("failed to read the largest design_id from sdss6db")?;
    get(&row, "design_id")
}

/// A `targetdb.version` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    pub pk: i64,
    pub robostrategy: Option<bool>,
}

/// The `targetdb.version` entry with this plan (plans are unique), if any.
pub fn version_by_plan(
    client: &mut impl GenericClient,
    plan: &str,
) -> anyhow::Result<Option<Version>> {
    let row = client
        .query_opt(
            "SELECT pk::bigint, robostrategy FROM targetdb.version WHERE plan = $1::text",
            &[&plan],
        )
        .context("failed to read targetdb.version from sdss6db")?;
    row.map(|row| {
        Ok(Version {
            pk: get(&row, "pk")?,
            robostrategy: get(&row, "robostrategy")?,
        })
    })
    .transpose()
}

/// The pk of each instrument in sdss6db, by label.
pub fn instruments(client: &mut impl GenericClient) -> anyhow::Result<HashMap<String, i64>> {
    let rows = client
        .query(
            "SELECT label::text, pk::bigint FROM targetdb.instrument",
            &[],
        )
        .context("failed to read the instruments from sdss6db")?;
    rows.iter()
        .map(|row| Ok((get(row, "label")?, get(row, "pk")?)))
        .collect()
}

/// Inserts the designs, with their new design_id. `assignment_hash` is a UUID string.
pub fn insert_designs(
    client: &mut impl GenericClient,
    designs: &[(i64, &Design)],
    design_version_pk: Option<i64>,
    design_mode_label: Option<&str>,
    assignment_hash: &str,
) -> anyhow::Result<u64> {
    let ids: Vec<i64> = designs.iter().map(|(id, _)| *id).collect();
    let run_on: Vec<Option<&str>> = designs.iter().map(|(_, d)| d.run_on.as_deref()).collect();
    client
        .execute(
            INSERT_DESIGNS_SQL,
            &[
                &ids,
                &run_on,
                &design_version_pk,
                &design_mode_label,
                &assignment_hash,
            ],
        )
        .context("failed to insert the designs into sdss6db")
}

/// A row of `targetdb.assignment`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AssignmentRow {
    pub carton_to_target_pk: i64,
    pub hole_pk: i64,
    pub instrument_pk: i64,
    pub design_id: i64,
}

/// A `targetdb.field` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    pub pk: i64,
    pub version_pk: Option<i64>,
    /// Label of the observatory.
    pub observatory: Option<String>,
}

/// The `targetdb.field` entries with this field_id, ordered by pk.
pub fn fields_by_field_id(
    client: &mut impl GenericClient,
    field_id: i64,
) -> anyhow::Result<Vec<Field>> {
    let rows = client
        .query(
            "SELECT f.pk::bigint, f.version_pk::bigint, obs.label::text AS observatory \
             FROM targetdb.field f \
             LEFT JOIN targetdb.observatory obs ON obs.pk = f.observatory_pk \
             WHERE f.field_id = $1::bigint ORDER BY f.pk",
            &[&field_id],
        )
        .context("failed to read targetdb.field from sdss6db")?;
    rows.iter()
        .map(|row| {
            Ok(Field {
                pk: get(row, "pk")?,
                version_pk: get(row, "version_pk")?,
                observatory: get(row, "observatory")?,
            })
        })
        .collect()
}

/// Whether `targetdb.design_mode` has an entry with this label.
pub fn design_mode_exists(client: &mut impl GenericClient, label: &str) -> anyhow::Result<bool> {
    let row = client
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM targetdb.design_mode WHERE label = $1::text)",
            &[&label],
        )
        .context("failed to read targetdb.design_mode from sdss6db")?;
    Ok(row.get(0))
}

/// The pk of the `targetdb.cadence` with this label (labels are unique), if any.
pub fn cadence_pk_by_label(
    client: &mut impl GenericClient,
    label: &str,
) -> anyhow::Result<Option<i64>> {
    let row = client
        .query_opt(
            "SELECT pk::bigint FROM targetdb.cadence WHERE label = $1::text",
            &[&label],
        )
        .context("failed to read targetdb.cadence from sdss6db")?;
    row.map(|row| get(&row, "pk")).transpose()
}

/// Number of designs, other than `exclude`, with assignments to these
/// `carton_to_target` entries.
pub fn designs_using_carton_to_targets(
    client: &mut impl GenericClient,
    c2t_pks: &[i64],
    exclude: &[i64],
) -> anyhow::Result<i64> {
    let row = client
        .query_one(
            "SELECT count(DISTINCT design_id)::bigint AS n FROM targetdb.assignment \
             WHERE carton_to_target_pk = ANY($1::bigint[]) \
               AND NOT design_id = ANY($2::bigint[])",
            &[&c2t_pks, &exclude],
        )
        .context("failed to count the designs that use the carton_to_target entries")?;
    get(&row, "n")
}

/// Sets `priority` and/or `cadence_pk` (those that are not `None`) of the
/// `carton_to_target` entries.
pub fn update_carton_to_targets(
    client: &mut impl GenericClient,
    c2t_pks: &[i64],
    priority: Option<i64>,
    cadence_pk: Option<i64>,
) -> anyhow::Result<u64> {
    client
        .execute(
            "UPDATE targetdb.carton_to_target \
             SET priority = COALESCE($2::bigint, priority), \
                 cadence_pk = COALESCE($3::bigint, cadence_pk) \
             WHERE pk = ANY($1::bigint[])",
            &[&c2t_pks, &priority, &cadence_pk],
        )
        .context("failed to update targetdb.carton_to_target in sdss6db")
}

/// The distinct non-NULL `exposure`s of the `design_to_field` entries of the field.
pub fn field_exposures(client: &mut impl GenericClient, field_pk: i64) -> anyhow::Result<Vec<i64>> {
    let rows = client
        .query(
            "SELECT DISTINCT exposure::bigint FROM targetdb.design_to_field \
             WHERE field_pk = $1::bigint AND exposure IS NOT NULL ORDER BY 1",
            &[&field_pk],
        )
        .context("failed to read targetdb.design_to_field from sdss6db")?;
    rows.iter().map(|row| get(row, "exposure")).collect()
}

/// Associates each design with the field, with its exposure as both `exposure` and
/// `field_exposure`. `entries` are (design_id, exposure) pairs.
pub fn insert_design_to_field(
    client: &mut impl GenericClient,
    entries: &[(i64, i64)],
    field_pk: i64,
) -> anyhow::Result<u64> {
    let (design_ids, exposures): (Vec<i64>, Vec<i64>) = entries.iter().copied().unzip();
    client
        .execute(
            "INSERT INTO targetdb.design_to_field \
                 (design_id, field_pk, exposure, field_exposure) \
             SELECT design_id, $3::bigint, exposure, exposure \
             FROM unnest($1::bigint[], $2::bigint[]) AS t(design_id, exposure)",
            &[&design_ids, &exposures, &field_pk],
        )
        .context("failed to insert into targetdb.design_to_field in sdss6db")
}

pub fn insert_assignments(
    client: &mut impl GenericClient,
    rows: &[AssignmentRow],
) -> anyhow::Result<u64> {
    let c2t: Vec<i64> = rows.iter().map(|r| r.carton_to_target_pk).collect();
    let holes: Vec<i64> = rows.iter().map(|r| r.hole_pk).collect();
    let instruments: Vec<i64> = rows.iter().map(|r| r.instrument_pk).collect();
    let designs: Vec<i64> = rows.iter().map(|r| r.design_id).collect();
    client
        .execute(
            INSERT_ASSIGNMENTS_SQL,
            &[&c2t, &holes, &instruments, &designs],
        )
        .context("failed to insert the assignments into sdss6db")
}

pub fn update_design_id_sequence(client: &mut impl GenericClient) -> anyhow::Result<()> {
    client
        .batch_execute(UPDATE_DESIGN_ID_SEQUENCE_SQL)
        .context("failed to update the design_id sequence in sdss6db")
}
