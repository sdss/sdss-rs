//! `sdss-copy-design`: copy a design from `sdss5db.targetdb` to `sdss6db.targetdb`, once or
//! several times, matching its targets to the SDSS-VI catalogue.

mod cli;
mod db;
mod hash;
mod load;
mod model;
mod report;
mod select;
mod table;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::File;
use std::io::BufWriter;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, bail};
use clap::Parser;
use sdss_db::Server;
use sdss_db::postgres::{Client, GenericClient};
use simplelog::{ColorChoice, ConfigBuilder, LevelFilter, LevelPadding, TermLogger, TerminalMode};

use crate::cli::Cli;
use crate::db::{AssignmentRow, CartonToTarget, Design};
use crate::model::{Category, Fibre, NewAssignment, Outcome, Status, angular_distance};
use crate::table::Table;

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();

    let level = if cli.debug {
        LevelFilter::Debug
    } else {
        LevelFilter::Info
    };
    TermLogger::init(
        level,
        ConfigBuilder::new()
            .add_filter_allow_str(env!("CARGO_CRATE_NAME"))
            .add_filter_allow_str("sdss_db")
            .set_thread_level(LevelFilter::Off)
            .set_level_padding(LevelPadding::Right)
            .build(),
        TerminalMode::Stderr,
        ColorChoice::Auto,
    )?;

    let options = Options::from_cli(&cli)?;
    log::info!(
        "Starting sdss-copy-design v{}",
        env!("CARGO_PKG_VERSION")
    );
    // Read before creating the output file, which can be the same file.
    let loaded = match &cli.input {
        Some(path) => {
            let (design, outcomes) = load::read_parquet(path)?;
            log::info!(
                "Loaded design {} with {} fibres from {}.",
                design.design_id,
                outcomes.len(),
                path.display()
            );
            Some((design, outcomes))
        }
        None => None,
    };
    let output = open_output(cli.output.as_deref())?;

    let connect_timeout = Duration::from_secs(cli.connect_timeout);
    let sdss6db = Server::new("sdss6db", &cli.sdss6db, connect_timeout)?;
    let mut client6 = sdss6db.connect()?;

    let design_version_pk = match &options.robostrategy_plan {
        Some(plan) => Some(robostrategy_version_pk(&mut client6, plan)?),
        None => None,
    };
    // --field-id requires --robostrategy-plan (checked by the CLI).
    let field = match (options.field_id, design_version_pk) {
        (Some(field_id), Some(version_pk)) => {
            let fields = db::fields_by_field_id(&mut client6, field_id)?;
            let field = choose_field(field_id, &fields, version_pk)?;
            log::info!(
                "Associating the new designs with field_id={field_id} (field pk={}).",
                field.pk
            );
            Some(field)
        }
        (Some(_), None) => bail!("--field-id requires --robostrategy-plan"),
        (None, _) => None,
    };
    let refs = Sdss6Refs {
        design_version_pk,
        field_pk: field.as_ref().map(|field| field.pk),
        priority: options.priority.map(i64::from),
        cadence_pk: match &options.cadence {
            Some(label) => Some(cadence_pk(&mut client6, label)?),
            None => None,
        },
        design_mode_label: match &options.design_mode {
            Some(label) => Some(design_mode_label(&mut client6, label)?),
            None => None,
        },
    };

    let (design, outcomes) = match loaded {
        Some(loaded) => {
            log::info!("Loading into the {sdss6db}.");
            loaded
        }
        None => {
            // Both are required by the CLI without --input.
            let (Some(design_id), Some(uri)) = (cli.design_id, &cli.sdss5db) else {
                bail!("DESIGN_ID and --sdss5db are required without --input");
            };
            let sdss5db = Server::new("sdss5db", uri, connect_timeout)?;
            log::info!("Copying from the {sdss5db} to the {sdss6db}.");
            let mut client5 = sdss5db.connect()?;
            prepare(&mut client5, &mut client6, &options, design_id)?
        }
    };
    report::log_summary(design.design_id, &outcomes);
    if let (Some(field_id), Some(field)) = (options.field_id, &field) {
        check_field_observatory(field_id, field, &outcomes);
    }

    // Written before inserting, so that the file can be loaded with --input if the
    // inserts fail.
    if let Some((path, out)) = output {
        report::write_parquet(BufWriter::new(out), &design, &outcomes)
            .with_context(|| format!("failed to write {}", path.display()))?;
        log::info!("Fibres written to {}.", path.display());
    }

    let mut tx = client6.transaction()?;
    let design_ids = insert(&mut tx, &options, &design, &outcomes, &refs)?;
    if cli.dry_run {
        tx.rollback()?;
        log::warn!("Dry run: changes to sdss6db have been rolled back.");
    } else {
        db::update_design_id_sequence(&mut tx)?;
        tx.commit()
            .context("failed to commit the changes to sdss6db")?;
        log::info!(
            "Copied design {} to sdss6db as {} design(s): {}.",
            design.design_id,
            design_ids.len(),
            format_ids(&design_ids)
        );
    }
    Ok(())
}

/// Creates the output file, if any, before doing anything else, so that a bad path is
/// found early.
fn open_output(path: Option<&Path>) -> anyhow::Result<Option<(&Path, File)>> {
    let Some(path) = path else {
        return Ok(None);
    };
    let file =
        File::create(path).with_context(|| format!("failed to create {}", path.display()))?;
    Ok(Some((path, file)))
}

/// A category of fibres replaced by position.
#[derive(Debug, Clone, PartialEq)]
struct Replacement {
    category: Category,
    cartons: Vec<String>,
    max_distance: f64,
}

/// The new designs: their design_ids, or how many, with consecutive design_ids after the
/// largest in sdss6db.
#[derive(Debug, Clone, PartialEq, Eq)]
enum NewDesigns {
    Ids(Vec<i64>),
    Count(usize),
}

impl NewDesigns {
    /// The number of new designs.
    fn len(&self) -> usize {
        match self {
            Self::Ids(ids) => ids.len(),
            Self::Count(count) => *count,
        }
    }
}

/// `count` consecutive design_ids after `max_design_id` (the largest in sdss6db, if any).
fn next_design_ids(max_design_id: Option<i64>, count: usize) -> Vec<i64> {
    (max_design_id.unwrap_or(0) + 1..).take(count).collect()
}

/// The validated options of the copy.
#[derive(Debug)]
struct Options {
    /// The design_ids in sdss6db, one for each copy of the design, or their number.
    new_designs: NewDesigns,
    /// The plan of the new catalogids in `catalogdb.version`. `None` with `--input`.
    xmatch_plan: Option<String>,
    robostrategy_plan: Option<String>,
    field_id: Option<i64>,
    /// The `design_to_field` exposures of the new designs, one per new design_id. `None`
    /// to number them after the largest exposure of the field.
    exposures: Option<Vec<i64>>,
    priority: Option<i32>,
    cadence: Option<String>,
    design_mode: Option<String>,
    allow_unmatched: bool,
    match_instrument: bool,
    allow_bright_neighbours: bool,
    science_cartons: Option<Vec<String>>,
    /// Standards first, then skies.
    replacements: Vec<Replacement>,
}

impl Options {
    fn from_cli(cli: &Cli) -> anyhow::Result<Self> {
        let new_designs = match cli.new_design_count {
            // At least 1 (checked by the CLI).
            Some(count) => NewDesigns::Count(count as usize),
            None => {
                let ids: Vec<i64> = cli.new_design_ids.iter().cloned().flatten().collect();
                if let Some(id) = first_duplicate(&ids) {
                    bail!("the new design_ids contain duplicates ({id})");
                }
                NewDesigns::Ids(ids)
            }
        };
        let exposures: Option<Vec<i64>> = cli
            .exposure
            .as_ref()
            .map(|ranges| ranges.iter().cloned().flatten().collect());
        if let Some(exposures) = &exposures {
            if exposures.len() != new_designs.len() {
                bail!(
                    "--exposure has {} exposures, but there are {} new designs",
                    exposures.len(),
                    new_designs.len()
                );
            }
            if let Some(exposure) = first_duplicate(exposures) {
                bail!("the exposures contain duplicates ({exposure})");
            }
        }
        for (name, distance) in [
            ("--sky-max-distance", cli.sky_max_distance),
            ("--std-max-distance", cli.std_max_distance),
        ] {
            if !(distance.is_finite() && distance > 0.0) {
                bail!("{name} must be a positive number of arcsec");
            }
        }

        if cli.allow_replacements && cli.sky_cartons.is_none() && cli.std_cartons.is_none() {
            bail!("--allow-replacements requires --sky-cartons or --std-cartons");
        }

        let replacements = [
            (
                Category::Standard,
                &cli.std_cartons,
                cli.std_max_distance,
            ),
            (
                Category::Sky,
                &cli.sky_cartons,
                cli.sky_max_distance,
            ),
        ]
        .into_iter()
        .filter_map(|(category, cartons, max_distance)| {
            cartons.as_ref().map(|cartons| Replacement {
                category,
                cartons: cartons.clone(),
                max_distance,
            })
        })
        .collect();

        Ok(Self {
            new_designs,
            xmatch_plan: cli.xmatch_plan.clone(),
            robostrategy_plan: cli.robostrategy_plan.clone(),
            field_id: cli.field_id,
            exposures,
            priority: cli.priority,
            cadence: cli.cadence.clone(),
            design_mode: cli.design_mode.clone(),
            allow_unmatched: cli.allow_unmatched,
            match_instrument: !cli.allow_instrument_mismatch,
            allow_bright_neighbours: cli.allow_bright_neighbours,
            science_cartons: cli.science_cartons.clone(),
            replacements,
        })
    }

    /// Whether fibres of this category are replaced by position.
    fn is_replaced(&self, category: Category) -> bool {
        self.replacements.iter().any(|r| r.category == category)
    }

    /// All the sdss6db cartons given in the options.
    fn cartons(&self) -> Vec<String> {
        let mut cartons: Vec<String> = self.science_cartons.clone().unwrap_or_default();
        for replacement in &self.replacements {
            cartons.extend(replacement.cartons.iter().cloned());
        }
        cartons
    }
}

fn first_duplicate(values: &[i64]) -> Option<i64> {
    let mut seen = HashSet::new();
    values.iter().copied().find(|value| !seen.insert(*value))
}

/// Formats design_ids compactly, with runs of consecutive ids as ranges, e.g.
/// `1, 5-7, 10`.
fn format_ids(ids: &[i64]) -> String {
    let mut sorted = ids.to_vec();
    sorted.sort_unstable();
    let mut runs: Vec<(i64, i64)> = Vec::new();
    for id in sorted {
        match runs.last_mut() {
            Some((_, last)) if *last + 1 == id => *last = id,
            _ => runs.push((id, id)),
        }
    }
    runs.iter()
        .map(|&(first, last)| {
            if first == last {
                first.to_string()
            } else {
                format!("{first}-{last}")
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// The pk of the `targetdb.version` entry of a robostrategy plan, for
/// `design.design_version_pk`.
fn robostrategy_version_pk(client6: &mut Client, plan: &str) -> anyhow::Result<i64> {
    match db::version_by_plan(client6, plan)? {
        Some(version) => {
            check_robostrategy_version(plan, &version)?;
            log::info!(
                "Using design_version_pk={} (robostrategy plan {plan}).",
                version.pk
            );
            Ok(version.pk)
        }
        None => bail!("robostrategy plan {plan:?} not found in targetdb.version in sdss6db"),
    }
}

/// The `catalogdb.version` id of a cross-match plan. Fails if there is no version, or more
/// than one, with this plan.
fn catalog_version_id(client6: &mut Client, plan: &str) -> anyhow::Result<i64> {
    let ids = db::catalog_version_ids(client6, plan)?;
    let id = single_catalog_version(plan, &ids)?;
    log::info!("Using catalog version_id={id} (cross-match plan {plan}).");
    Ok(id)
}

fn single_catalog_version(plan: &str, ids: &[i64]) -> anyhow::Result<i64> {
    match ids {
        [id] => Ok(*id),
        [] => bail!("cross-match plan {plan:?} not found in catalogdb.version in sdss6db"),
        _ => bail!(
            "cross-match plan {plan:?} has several entries in catalogdb.version in sdss6db \
             (ids {ids:?})"
        ),
    }
}

/// Rows of sdss6db that the new designs refer to.
#[derive(Debug, Clone, Default)]
struct Sdss6Refs {
    /// `design.design_version_pk`.
    design_version_pk: Option<i64>,
    /// The `targetdb.field` pk the designs are associated with in `design_to_field`.
    field_pk: Option<i64>,
    /// `carton_to_target.priority` of the entries of the new assignments.
    priority: Option<i64>,
    /// `carton_to_target.cadence_pk` of the entries of the new assignments.
    cadence_pk: Option<i64>,
    /// `design.design_mode_label`.
    design_mode_label: Option<String>,
}

/// The values left NULL (or rows not inserted) in sdss6db for the new designs, with the
/// option that sets them, if any.
fn unset_values(refs: &Sdss6Refs) -> Vec<&'static str> {
    let mut values = Vec::new();
    if refs.design_mode_label.is_none() {
        values.push("design.design_mode_label (NULL; set with --design-mode)");
    }
    if refs.design_version_pk.is_none() {
        values.push("design.design_version_pk (NULL; set with --robostrategy-plan)");
    }
    if refs.field_pk.is_none() {
        values.push("design_to_field (no entries: the designs have no field; set with --field-id)");
    }
    values
}

/// The `design_to_field` exposures of the new designs, in the order of the new design_ids:
/// those of `--exposure`, or else consecutive exposures after the largest of the
/// `existing` exposures of the field (from 0 if there are none).
fn design_exposures(options: &Options, existing: &[i64]) -> Vec<i64> {
    match &options.exposures {
        Some(exposures) => exposures.clone(),
        None => {
            let first = existing.iter().max().map_or(0, |max| max + 1);
            (first..).take(options.new_designs.len()).collect()
        }
    }
}

/// Checks that `targetdb.design_mode` has an entry with this label, and returns it.
fn design_mode_label(client6: &mut Client, label: &str) -> anyhow::Result<String> {
    if !db::design_mode_exists(client6, label)? {
        bail!("design mode {label:?} not found in targetdb.design_mode in sdss6db");
    }
    log::info!("Using design_mode_label={label}.");
    Ok(label.to_owned())
}

/// The pk of the `targetdb.cadence` with this label.
fn cadence_pk(client6: &mut Client, label: &str) -> anyhow::Result<i64> {
    let Some(pk) = db::cadence_pk_by_label(client6, label)? else {
        bail!("cadence {label:?} not found in targetdb.cadence in sdss6db");
    };
    log::info!("Using cadence_pk={pk} (cadence {label}).");
    Ok(pk)
}

/// Chooses the field with a field_id among its `targetdb.field` entries: the one of the
/// robostrategy version.
fn choose_field(field_id: i64, fields: &[db::Field], version_pk: i64) -> anyhow::Result<db::Field> {
    if fields.is_empty() {
        bail!("field_id {field_id} not found in targetdb.field in sdss6db");
    }
    let candidates: Vec<&db::Field> = fields
        .iter()
        .filter(|field| field.version_pk == Some(version_pk))
        .collect();
    match candidates.as_slice() {
        [field] => Ok((*field).clone()),
        [] => {
            let versions: Vec<String> = fields
                .iter()
                .map(|field| {
                    field
                        .version_pk
                        .map_or("NULL".to_owned(), |pk| pk.to_string())
                })
                .collect();
            bail!(
                "field_id {field_id} has no entry in targetdb.field for the robostrategy plan \
                 (version_pk={version_pk}); its entries have version_pk {}",
                versions.join(", ")
            )
        }
        _ => bail!(
            "field_id {field_id} has {} entries in targetdb.field with version_pk={version_pk}",
            candidates.len()
        ),
    }
}

/// Warns if the observatory of the field is not that of the holes of the design.
fn check_field_observatory(field_id: i64, field: &db::Field, outcomes: &[Outcome]) {
    let observatories: BTreeSet<&str> = outcomes
        .iter()
        .map(|outcome| outcome.fibre.observatory.as_str())
        .collect();
    if let Some(observatory) = &field.observatory
        && !observatories.contains(observatory.as_str())
    {
        log::warn!(
            "field_id {field_id} is at {observatory}, but the design is at {}.",
            observatories.into_iter().collect::<Vec<_>>().join(", ")
        );
    }
}

/// Fails if a `targetdb.version` entry is not a robostrategy version.
fn check_robostrategy_version(plan: &str, version: &db::Version) -> anyhow::Result<()> {
    if version.robostrategy != Some(true) {
        bail!(
            "plan {plan:?} in targetdb.version in sdss6db (pk={}) is not a robostrategy plan",
            version.pk
        );
    }
    Ok(())
}

/// The error for something that can't be matched, or a warning if
/// `--allow-unmatched`. The table is included in the error, or logged after the warning.
fn unmatched(allow_unmatched: bool, message: &str, table: Table) -> anyhow::Result<()> {
    let table = table.truncated();
    if !allow_unmatched {
        bail!("{message}\n{table}");
    }
    log::warn!("{message} These fibres will be left unassigned.\n{table}");
    Ok(())
}

/// Reads the design from sdss5db and finds the new assignment of each fibre in sdss6db.
/// Doesn't change anything.
fn prepare(
    client5: &mut Client,
    client6: &mut Client,
    options: &Options,
    design_id: i64,
) -> anyhow::Result<(Design, Vec<Outcome>)> {
    // Required by the CLI without --input.
    let plan = options
        .xmatch_plan
        .as_deref()
        .context("--xmatch-plan is required without --input")?;
    let version_id = catalog_version_id(client6, plan)?;

    let cartons = options.cartons();
    if !cartons.is_empty() {
        let existing = db::existing_cartons(client6, &cartons)?;
        let missing: BTreeSet<&String> = cartons
            .iter()
            .filter(|carton| !existing.contains(*carton))
            .collect();
        if !missing.is_empty() {
            bail!("cartons not found in sdss6db: {missing:?}");
        }
    }

    log::debug!("Retrieving the assignments from sdss5db.");
    let Some(design) = db::sdss5_designs(client5, &[design_id])?.pop() else {
        bail!("design {design_id} not found in sdss5db");
    };
    let fibres = db::sdss5_assignments(client5, &[design_id])?;
    if fibres.is_empty() {
        bail!("design {design_id} has no assignments in sdss5db");
    }
    log::info!(
        "Retrieved {} assignments of design {design_id} from sdss5db.",
        fibres.len()
    );

    // New carton_to_target entry and replacement distance of each fibre, by pk.
    let mut selected: BTreeMap<i64, (Status, CartonToTarget, Option<f64>)> = BTreeMap::new();

    // Fibres matched using sdss_id_flat: all except those replaced by position.
    let to_match: Vec<&Fibre> = fibres
        .iter()
        .filter(|fibre| !options.is_replaced(fibre.category))
        .collect();
    if !to_match.is_empty() {
        for (pk, entry) in match_fibres(client6, &to_match, options, version_id)? {
            selected.insert(pk, (Status::Matched, entry, None));
        }
    }

    for replacement in &options.replacements {
        let category = replacement.category;
        let to_replace: Vec<&Fibre> = fibres
            .iter()
            .filter(|fibre| fibre.category == category)
            .collect();
        if to_replace.is_empty() {
            continue;
        }
        let design_of: HashMap<i64, i64> = fibres
            .iter()
            .map(|fibre| (fibre.assignment_pk, fibre.design_id))
            .collect();
        let used: HashSet<(i64, i64)> = selected
            .iter()
            .map(|(pk, (_, entry, _))| (design_of[pk], entry.catalogid))
            .collect();

        log::debug!("Replacing the {category} fibres.");
        let nearby = db::nearby_targets(client6, &to_replace, replacement.max_distance)?;
        let nearby_catalogids: Vec<i64> = nearby
            .iter()
            .map(|target| target.catalogid)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let c2t = db::carton_to_targets(
            client6,
            &nearby_catalogids,
            options.allow_bright_neighbours,
        )?;
        let candidates = select::build_candidates(&to_replace, &nearby, &c2t, &replacement.cartons);
        let replaced = select::replace_by_position(&to_replace, candidates, &used);

        let without: Vec<&Fibre> = to_replace
            .iter()
            .copied()
            .filter(|fibre| !replaced.contains_key(&fibre.assignment_pk))
            .collect();
        if !without.is_empty() {
            let mut counts: BTreeMap<(&str, &str), usize> = BTreeMap::new();
            for fibre in &without {
                *counts
                    .entry((&fibre.instrument, &fibre.carton))
                    .or_default() += 1;
            }
            let mut table = Table::new(
                format!(
                    "{} fibres without replacement",
                    capitalise(category.as_str())
                ),
                &["instrument", "carton", "n_unmatched"],
            )
            .align_counts();
            for ((instrument, carton), n) in counts {
                table.add_row(vec![
                    instrument.to_owned(),
                    carton.to_owned(),
                    n.to_string(),
                ]);
            }
            unmatched(
                options.allow_unmatched,
                &format!(
                    "{} {category} fibres have no replacement within {} arcsec in {:?}.",
                    without.len(),
                    replacement.max_distance,
                    replacement.cartons
                ),
                table,
            )?;
        }

        if !replaced.is_empty() {
            let mut distances: Vec<f64> = replaced.values().map(|(_, d)| *d).collect();
            distances.sort_by(f64::total_cmp);
            log::info!(
                "Replaced {} {category} fibres (median distance {:.2} arcsec, maximum {:.2} arcsec).",
                replaced.len(),
                median(&distances),
                distances[distances.len() - 1]
            );
        }
        for (pk, (entry, distance)) in replaced {
            selected.insert(pk, (Status::Replaced, entry, Some(distance)));
        }
    }

    if selected.is_empty() {
        bail!("no assignments left to copy");
    }

    let hole_pks = hole_pks(client6, &fibres, &selected)?;

    // One outcome per original fibre, with the new assignment if there is one.
    let new_catalogids: Vec<i64> = selected
        .values()
        .map(|(_, entry, _)| entry.catalogid)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let coords = db::catalog_coords(client6, &new_catalogids)?;
    let outcomes =
        fibres
            .into_iter()
            .map(|fibre| {
                let new = selected.remove(&fibre.assignment_pk).map(
                    |(status, c2t, replacement_distance)| NewAssignment {
                        status,
                        hole_pk: hole_pks[&fibre.assignment_pk],
                        c2t,
                        replacement_distance,
                    },
                );
                let (new_ra, new_dec) = new
                    .as_ref()
                    .and_then(|new| coords.get(&new.c2t.catalogid).copied())
                    .unwrap_or_default();
                let new_distance = match (fibre.ra, fibre.dec, new_ra, new_dec) {
                    (Some(ra1), Some(dec1), Some(ra2), Some(dec2)) => {
                        Some(angular_distance(ra1, dec1, ra2, dec2))
                    }
                    _ => None,
                };
                Outcome {
                    fibre,
                    new,
                    new_ra,
                    new_dec,
                    new_distance,
                }
            })
            .collect();

    Ok((design, outcomes))
}

/// Matches the catalogids of the fibres to sdss6 catalogids using `sdss_id_flat`, and
/// selects a `carton_to_target` entry for each one.
fn match_fibres(
    client6: &mut Client,
    fibres: &[&Fibre],
    options: &Options,
    version_id: i64,
) -> anyhow::Result<BTreeMap<i64, CartonToTarget>> {
    let catalogids: Vec<i64> = fibres
        .iter()
        .map(|fibre| fibre.catalogid)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    log::debug!("Matching the catalogids in sdss6db.");
    let matches = db::catalogid_matches(client6, &catalogids, version_id)?;
    let matched: HashSet<i64> = matches.iter().map(|m| m.catalogid).collect();

    let (fibres, without_match): (Vec<&Fibre>, Vec<&Fibre>) = fibres
        .iter()
        .partition(|fibre| matched.contains(&fibre.catalogid));
    if !without_match.is_empty() {
        let mut by_carton: BTreeMap<&str, BTreeSet<i64>> = BTreeMap::new();
        for fibre in &without_match {
            by_carton
                .entry(&fibre.carton)
                .or_default()
                .insert(fibre.catalogid);
        }
        let mut table =
            Table::new("Unmatched catalogids", &["carton", "n_unmatched"]).align_counts();
        for (carton, ids) in &by_carton {
            table.add_row(vec![(*carton).to_owned(), ids.len().to_string()]);
        }
        let n_catalogids = without_match
            .iter()
            .map(|fibre| fibre.catalogid)
            .collect::<HashSet<_>>()
            .len();
        unmatched(
            options.allow_unmatched,
            &format!(
                "{n_catalogids} catalogids could not be matched to catalog version_id={version_id} \
                 in sdss6db ({} fibres).",
                without_match.len()
            ),
            table,
        )?;
    }
    log::info!("Matched {} catalogids.", matched.len());

    let mut n_new: HashMap<i64, usize> = HashMap::new();
    for m in &matches {
        *n_new.entry(m.catalogid).or_default() += 1;
    }
    let n_multiple = n_new.values().filter(|n| **n > 1).count();
    if n_multiple > 0 {
        log::warn!(
            "{n_multiple} sdss5 catalogids match more than one sdss6 catalogid. \
             The sdss6 catalogids of the sdss_id in which the sdss5 catalogid has rank 1 \
             are preferred when selecting a carton_to_target entry."
        );
    }

    if fibres.is_empty() {
        return Ok(BTreeMap::new());
    }

    log::debug!("Selecting the carton_to_target entries.");
    let new_catalogids: Vec<i64> = matches
        .iter()
        .map(|m| m.new_catalogid)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let c2t = db::carton_to_targets(
        client6,
        &new_catalogids,
        options.allow_bright_neighbours,
    )?;
    let selection = select::select_carton_to_target(
        &fibres,
        &matches,
        &c2t,
        options.match_instrument,
        options.science_cartons.as_deref(),
    );

    if !selection.without.is_empty() {
        let mut table = Table::new(
            "Assignments without carton_to_target",
            &["holeid", "instrument", "catalogid", "carton"],
        );
        for fibre in &selection.without {
            table.add_row(vec![
                fibre.holeid.clone(),
                fibre.instrument.clone(),
                fibre.catalogid.to_string(),
                fibre.carton.clone(),
            ]);
        }
        unmatched(
            options.allow_unmatched,
            &format!(
                "{} assignments have no carton_to_target entry in sdss6db for the matched \
                 catalogid{}{}{}.",
                selection.without.len(),
                if options.match_instrument {
                    " and instrument"
                } else {
                    ""
                },
                if options.science_cartons.is_some() {
                    " in the requested science cartons"
                } else {
                    ""
                },
                if options.allow_bright_neighbours {
                    String::new()
                } else {
                    format!(
                        " (entries in {} cartons are not used)",
                        db::EXCLUDED_PROGRAM
                    )
                },
            ),
            table,
        )?;
    }
    if selection.n_mismatch > 0 {
        log::warn!(
            "{} assignments use a carton_to_target entry for a different instrument than the \
             fibre.",
            selection.n_mismatch
        );
    }

    Ok(selection.selected)
}

/// The sdss6db `hole_pk` of each selected fibre. Fails if any hole is missing.
fn hole_pks<T>(
    client6: &mut Client,
    fibres: &[Fibre],
    selected: &BTreeMap<i64, T>,
) -> anyhow::Result<HashMap<i64, i64>> {
    let holes = db::holes(client6)?;
    let mut hole_pks = HashMap::new();
    let mut missing: BTreeSet<(&str, &str)> = BTreeSet::new();
    for fibre in fibres
        .iter()
        .filter(|fibre| selected.contains_key(&fibre.assignment_pk))
    {
        match holes.get(&(fibre.holeid.clone(), fibre.observatory.clone())) {
            Some(pk) => {
                hole_pks.insert(fibre.assignment_pk, *pk);
            }
            None => {
                missing.insert((&fibre.holeid, &fibre.observatory));
            }
        }
    }
    if !missing.is_empty() {
        let mut table = Table::new("Missing holes", &["holeid", "observatory"]);
        for (holeid, observatory) in &missing {
            table.add_row(vec![
                (*holeid).to_owned(),
                (*observatory).to_owned(),
            ]);
        }
        bail!(
            "{} holes not found in sdss6db.\n{}",
            missing.len(),
            table.truncated()
        );
    }
    Ok(hole_pks)
}

/// Inserts the design and its assigned fibres into sdss6db, once for each new design_id.
/// The fibres are assigned to the instrument of the original assignment.
fn insert(
    client6: &mut impl GenericClient,
    options: &Options,
    design: &Design,
    outcomes: &[Outcome],
    refs: &Sdss6Refs,
) -> anyhow::Result<Vec<i64>> {
    let design_ids = match &options.new_designs {
        NewDesigns::Ids(ids) => {
            let existing = db::existing_design_ids(client6, ids)?;
            if !existing.is_empty() {
                bail!(
                    "design_ids already exist in sdss6db: {}",
                    format_ids(&existing)
                );
            }
            ids.clone()
        }
        NewDesigns::Count(count) => {
            let ids = next_design_ids(db::max_design_id(client6)?, *count);
            log::info!("Using the new design_ids {}.", format_ids(&ids));
            ids
        }
    };
    let instruments = db::instruments(client6)?;

    // The assignments of one copy, with the design_id to be set for each copy.
    let assignments = outcomes
        .iter()
        .filter_map(|outcome| Some((outcome, outcome.new.as_ref()?)))
        .map(|(outcome, new)| {
            let instrument = &outcome.fibre.instrument;
            Ok(AssignmentRow {
                carton_to_target_pk: new.c2t.pk,
                hole_pk: new.hole_pk,
                instrument_pk: *instruments
                    .get(instrument)
                    .with_context(|| format!("instrument {instrument} not found in sdss6db"))?,
                design_id: 0,
            })
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    let rows = copy_assignments(&assignments, &design_ids);

    let unset = unset_values(refs);
    if !unset.is_empty() {
        log::warn!(
            "Values that will be left unset in sdss6db for the new designs, to be filled in \
             later if needed:\n{}",
            unset
                .iter()
                .map(|value| format!("  - {value}"))
                .collect::<Vec<_>>()
                .join("\n")
        );
    }

    log::debug!("Inserting the designs into sdss6db.");
    let designs: Vec<(i64, &Design)> = design_ids.iter().map(|&id| (id, design)).collect();
    // The same for all the copies, which have the same assignments.
    let assignment_hash = hash::assignment_hash(outcomes.iter().filter_map(|outcome| {
        let new = outcome.new.as_ref()?;
        Some((outcome.fibre.holeid.as_str(), new.c2t.pk))
    }));
    log::debug!("Using assignment_hash={assignment_hash}.");
    let n_designs = db::insert_designs(
        client6,
        &designs,
        refs.design_version_pk,
        refs.design_mode_label.as_deref(),
        &assignment_hash,
    )?;
    let n_assignments = db::insert_assignments(client6, &rows)?;
    log::debug!("Inserted {n_designs} designs and {n_assignments} assignments.");
    if let Some(field_pk) = refs.field_pk {
        let existing = db::field_exposures(client6, field_pk)?;
        let exposures = design_exposures(options, &existing);
        let used: Vec<i64> = exposures
            .iter()
            .copied()
            .filter(|exposure| existing.contains(exposure))
            .collect();
        if !used.is_empty() {
            log::warn!(
                "Exposures already used by other designs of the field: {}.",
                format_ids(&used)
            );
        }
        log::info!(
            "Using exposure and field_exposure {} in design_to_field.",
            format_ids(&exposures)
        );
        let entries: Vec<(i64, i64)> = design_ids.iter().copied().zip(exposures).collect();
        let n = db::insert_design_to_field(client6, &entries, field_pk)?;
        log::debug!("Inserted {n} design_to_field entries.");
    }

    if refs.priority.is_some() || refs.cadence_pk.is_some() {
        let c2t_pks: Vec<i64> = outcomes
            .iter()
            .filter_map(|outcome| Some(outcome.new.as_ref()?.c2t.pk))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let n_other = db::designs_using_carton_to_targets(client6, &c2t_pks, &design_ids)?;
        let changes: Vec<String> = [
            refs.priority.map(|p| format!("priority={p}")),
            refs.cadence_pk.map(|pk| format!("cadence_pk={pk}")),
        ]
        .into_iter()
        .flatten()
        .collect();
        let n = db::update_carton_to_targets(client6, &c2t_pks, refs.priority, refs.cadence_pk)?;
        if n_other > 0 {
            log::warn!(
                "Set {} in {n} carton_to_target entries, also used by {n_other} other designs.",
                changes.join(", ")
            );
        } else {
            log::info!(
                "Set {} in {n} carton_to_target entries.",
                changes.join(", ")
            );
        }
    }
    Ok(design_ids)
}

/// The assignments of one copy of the design, repeated for each new design_id.
fn copy_assignments(assignments: &[AssignmentRow], design_ids: &[i64]) -> Vec<AssignmentRow> {
    design_ids
        .iter()
        .flat_map(|&design_id| {
            assignments
                .iter()
                .map(move |row| AssignmentRow { design_id, ..*row })
        })
        .collect()
}

fn capitalise(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

fn median(sorted: &[f64]) -> f64 {
    let n = sorted.len();
    if n % 2 == 1 {
        sorted[n / 2]
    } else {
        (sorted[n / 2 - 1] + sorted[n / 2]) / 2.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(args: &[&str]) -> anyhow::Result<Options> {
        let args = [
            "sdss-copy-design",
            "--sdss5db",
            "x",
            "--sdss6db",
            "y",
            "--xmatch-plan",
            "2.0.2",
        ]
        .iter()
        .chain(args);
        Options::from_cli(&Cli::try_parse_from(args)?)
    }

    #[test]
    fn validate_design_ids() {
        let opts = options(&["5", "-N", "1,10-12", "-N", "3"]).unwrap();
        assert_eq!(
            opts.new_designs,
            NewDesigns::Ids(vec![1, 10, 11, 12, 3])
        );
        assert!(opts.match_instrument && opts.replacements.is_empty());

        assert!(options(&["5", "-N", "1,1"]).is_err());
        assert!(options(&["5", "-N", "1-3,3"]).is_err());
        assert!(options(&["5", "-N", "1", "--sky-max-distance", "0"]).is_err());
        let sky = ["--allow-replacements", "--sky-cartons", "a"];
        assert!(
            options(&[&["5", "-N", "1", "--sky-max-distance", "0"][..], &sky].concat()).is_err()
        );
        assert!(
            options(&[&["5", "-N", "1", "--sky-max-distance", "5"][..], &sky].concat()).is_ok()
        );
    }

    #[test]
    fn allow_replacements() {
        // The carton lists and distances require --allow-replacements.
        assert!(options(&["5", "-N", "1", "--sky-cartons", "a"]).is_err());
        assert!(options(&["5", "-N", "1", "--std-cartons", "a"]).is_err());
        assert!(options(&["5", "-N", "1", "--std-max-distance", "3"]).is_err());
        assert!(
            options(&[
                "5",
                "-N",
                "1",
                "--allow-replacements",
                "--std-max-distance",
                "3"
            ])
            .is_err()
        );
        // --allow-replacements requires at least one carton list.
        assert!(options(&["5", "-N", "1", "--allow-replacements"]).is_err());
        let opts =
            options(&["5", "-N", "1", "--allow-replacements", "--std-cartons", "a"]).unwrap();
        assert!(opts.is_replaced(Category::Standard) && !opts.is_replaced(Category::Sky));
    }

    #[test]
    fn robostrategy_version() {
        let version = |robostrategy| db::Version {
            pk: 347,
            robostrategy,
        };
        assert!(check_robostrategy_version("taurus-3", &version(Some(true))).is_ok());
        for robostrategy in [Some(false), None] {
            let err = check_robostrategy_version("2.0.1", &version(robostrategy)).unwrap_err();
            assert!(err.to_string().contains("not a robostrategy plan"));
        }
    }

    #[test]
    fn choose_fields() {
        let field = |pk, version_pk| db::Field {
            pk,
            version_pk,
            observatory: Some("APO".into()),
        };
        assert!(choose_field(10, &[], 347).is_err());

        // One entry per robostrategy version.
        let fields = [field(2, Some(347)), field(5, Some(400)), field(6, None)];
        assert_eq!(choose_field(10, &fields, 347).unwrap().pk, 2);
        assert_eq!(choose_field(10, &fields, 400).unwrap().pk, 5);
        let err = choose_field(10, &fields, 300).unwrap_err().to_string();
        assert!(err.contains("347, 400, NULL"), "{err}");
        let same = [field(2, Some(347)), field(5, Some(347))];
        assert!(choose_field(10, &same, 347).is_err());
    }

    #[test]
    fn catalog_versions() {
        assert_eq!(
            single_catalog_version("2.0.2", &[101]).unwrap(),
            101
        );
        let err = single_catalog_version("9.9.9", &[])
            .unwrap_err()
            .to_string();
        assert!(err.contains("not found"), "{err}");
        let err = single_catalog_version("2.0.2", &[100, 101])
            .unwrap_err()
            .to_string();
        assert!(err.contains("[100, 101]"), "{err}");
    }

    #[test]
    fn format_design_ids() {
        assert_eq!(format_ids(&[3]), "3");
        assert_eq!(
            format_ids(&[12, 10, 11, 1, 3, 4]),
            "1, 3-4, 10-12"
        );
        assert_eq!(
            format_ids(&(100..=200).collect::<Vec<_>>()),
            "100-200"
        );
    }

    #[test]
    fn copies() {
        let row = |c2t, design_id| AssignmentRow {
            carton_to_target_pk: c2t,
            hole_pk: 7,
            instrument_pk: 1,
            design_id,
        };
        let rows = copy_assignments(&[row(50, 0), row(51, 0)], &[100, 101]);
        assert_eq!(
            rows,
            [row(50, 100), row(51, 100), row(50, 101), row(51, 101)]
        );
    }

    #[test]
    fn replacements() {
        let opts = options(&[
            "5",
            "-N",
            "1",
            "--allow-replacements",
            "--sky-cartons",
            "sky_a,sky_b",
            "--std-cartons",
            "std_a",
            "--std-max-distance",
            "3",
            "--science-cartons",
            "sci",
            "--allow-instrument-mismatch",
        ])
        .unwrap();
        assert!(!opts.match_instrument);
        // Standards first, then skies.
        assert_eq!(
            opts.replacements,
            [
                Replacement {
                    category: Category::Standard,
                    cartons: vec!["std_a".into()],
                    max_distance: 3.0
                },
                Replacement {
                    category: Category::Sky,
                    cartons: vec!["sky_a".into(), "sky_b".into()],
                    max_distance: 10.0
                },
            ]
        );
        assert!(opts.is_replaced(Category::Sky) && !opts.is_replaced(Category::Science));
        assert_eq!(opts.cartons(), ["sci", "std_a", "sky_a", "sky_b"]);
    }

    #[test]
    fn unset() {
        let none = Sdss6Refs::default();
        assert_eq!(
            unset_values(&none),
            [
                "design.design_mode_label (NULL; set with --design-mode)",
                "design.design_version_pk (NULL; set with --robostrategy-plan)",
                "design_to_field (no entries: the designs have no field; set with --field-id)",
            ]
        );

        let all = Sdss6Refs {
            design_version_pk: Some(347),
            field_pk: Some(2),
            design_mode_label: Some("dark_rm".into()),
            ..Sdss6Refs::default()
        };
        assert!(unset_values(&all).is_empty());
    }

    #[test]
    fn new_design_count() {
        let opts = options(&["5", "--new-design-count", "3"]).unwrap();
        assert_eq!(opts.new_designs, NewDesigns::Count(3));
        assert_eq!(opts.new_designs.len(), 3);
        assert_eq!(
            next_design_ids(Some(821667), 3),
            [821668, 821669, 821670]
        );
        assert_eq!(next_design_ids(None, 2), [1, 2]);

        // --exposure must match the count.
        let field = ["--field-id", "210145", "--robostrategy-plan", "taurus-3"];
        let count = ["5", "--new-design-count", "2"];
        assert!(options(&[&count[..], &["--exposure", "0-1"], &field].concat()).is_ok());
        assert!(options(&[&count[..], &["--exposure", "0-2"], &field].concat()).is_err());
    }

    #[test]
    fn exposures() {
        let field = ["--field-id", "210145", "--robostrategy-plan", "taurus-3"];
        let with = |args: &[&str]| options(&[args, &field].concat());

        let opts = with(&["5", "-N", "10-12", "--exposure", "4,0-1"]).unwrap();
        assert_eq!(opts.exposures, Some(vec![4, 0, 1]));
        assert_eq!(design_exposures(&opts, &[0, 1, 2]), [4, 0, 1]);
        // One exposure per new design_id, without duplicates.
        assert!(with(&["5", "-N", "10-12", "--exposure", "0-1"]).is_err());
        assert!(with(&["5", "-N", "10-12", "--exposure", "0-3"]).is_err());
        assert!(with(&["5", "-N", "10-12", "--exposure", "0-1,1"]).is_err());

        // After the largest exposure of the field, or from 0.
        let opts = with(&["5", "-N", "10-12"]).unwrap();
        assert_eq!(opts.exposures, None);
        assert_eq!(design_exposures(&opts, &[]), [0, 1, 2]);
        assert_eq!(design_exposures(&opts, &[0, 5, 2]), [6, 7, 8]);
    }

    #[test]
    fn median_of_sorted() {
        assert_eq!(median(&[1.0]), 1.0);
        assert_eq!(median(&[1.0, 2.0, 4.0]), 2.0);
        assert_eq!(median(&[1.0, 2.0, 4.0, 10.0]), 3.0);
        assert_eq!(capitalise("sky"), "Sky");
    }
}
