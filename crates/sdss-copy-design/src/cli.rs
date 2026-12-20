//! Command-line interface definition.

use std::ops::RangeInclusive;
use std::path::PathBuf;

use clap::Parser;

/// Copies a design from `sdss5db.targetdb` to `sdss6db.targetdb`, once or several times
/// with different design_ids.
///
/// The fibre assignments (hole, instrument, catalogid) of the design are read from
/// sdss5db. The sdss5 catalogids are converted to sdss6 catalogids by self-joining
/// `catalogdb.sdss_id_flat` in sdss6db on `sdss_id`. Each assignment is then linked to a
/// `carton_to_target` entry in sdss6db for the new catalogid and the same instrument. If
/// an sdss5 catalogid is in several `sdss_id`s, and so matches several sdss6 catalogids,
/// the entries of the `sdss_id` in which it has rank 1 are preferred. If several entries
/// are still possible, the one with the highest pk is used. The copy fails if any
/// catalogid, hole, or `carton_to_target` entry cannot be matched, unless
/// `--allow-unmatched` is passed, in which case those fibres are left unassigned.
///
/// Fibres are not assigned to targets in sdss6db cartons of the `ops_bright` program
/// (bright neighbours), unless `--allow-bright-neighbours` is passed.
///
/// Sky fibres (assignments to `ops_sky*` cartons in sdss5db) cannot be matched using
/// `sdss_id_flat`, since skies are not included in it. With `--allow-replacements` and
/// `--sky-cartons`, each sky fibre is instead assigned to a nearby unused sky from those
/// sdss6db cartons, with the same instrument as the fibre. Standard fibres (`ops_std*`
/// cartons) are handled in the same way with `--std-cartons`. Robot reach and collisions
/// are not checked for the replacements. No fibre is replaced without
/// `--allow-replacements`.
///
/// Only `targetdb.design`, `targetdb.assignment` and, with `--field-id`,
/// `targetdb.design_to_field` are populated. `field` and `design_mode` are not touched
/// (`design_mode_label` is set with `--design-mode`; a warning lists the values to fill
/// in later). `assignment_hash` is computed from the new assignments as mugatu does.
/// `mugatu_version` is left NULL. The same design and assignments are inserted
/// for each new design_id. All the inserts are done in a single transaction.
///
/// WARNING: `--priority` and `--cadence` OVERWRITE the `priority` and `cadence_pk` of
/// EXISTING `targetdb.carton_to_target` entries. The new assignments use the existing
/// entries, which are usually shared with many other designs: their targets are changed
/// too, and the previous values are lost. Use `--dry-run` first: the number of other
/// designs affected is logged.
///
/// Connection URIs follow the libpq format (`postgresql://user@host:port/dbname` or
/// `host=... user=... dbname=...`). Passwords not included in the URI are read from
/// `~/.pgpass` (or the file pointed to by `PGPASSFILE`).
#[derive(Debug, Parser)]
#[command(version, about, long_about)]
pub struct Cli {
    /// The design_id in sdss5db to copy. Not used with `--input`.
    #[arg(
        value_name = "DESIGN_ID",
        required_unless_present = "input",
        conflicts_with = "input"
    )]
    pub design_id: Option<i64>,

    /// Load the design and the new assignments of its fibres from a Parquet file written
    /// with `--output` (for example by a dry run, maybe edited), instead of reading the
    /// design from sdss5db and matching its fibres. sdss5db is not used, and the matching
    /// options don't apply. The other options apply as usual.
    #[arg(
        short,
        long,
        value_name = "FILE",
        conflicts_with_all = [
            "xmatch_plan",
            "allow_unmatched",
            "allow_instrument_mismatch",
            "allow_bright_neighbours",
            "allow_replacements",
            "science_cartons",
            "sky_cartons",
            "sky_max_distance",
            "std_cartons",
            "std_max_distance",
        ]
    )]
    pub input: Option<PathBuf>,

    /// The new design_id(s) in sdss6db: single design_ids or inclusive ranges (e.g.
    /// `100-200`). Repeat the option or separate them with commas. The design is copied
    /// once for each new design_id. Required, unless `--new-design-count` is used.
    #[arg(
        short = 'N',
        long,
        value_name = "IDS",
        required_unless_present = "new_design_count",
        conflicts_with = "new_design_count",
        value_delimiter = ',',
        value_parser = parse_id_range
    )]
    pub new_design_ids: Vec<RangeInclusive<i64>>,

    /// Copy the design this number of times, with consecutive design_ids after the largest
    /// design_id in `targetdb.design` in sdss6db. Instead of `--new-design-ids`.
    #[arg(
        long,
        value_name = "COUNT",
        value_parser = clap::value_parser!(u32).range(1..)
    )]
    pub new_design_count: Option<u32>,

    /// Connection URI for sdss5db, where the design is read from. Not used with `--input`.
    #[arg(
        long,
        env = "SDSS_COPY_DESIGN_SDSS5DB",
        value_name = "URI",
        hide_env_values = true,
        required_unless_present = "input"
    )]
    pub sdss5db: Option<String>,

    /// Connection URI for sdss6db, where the designs are inserted.
    #[arg(
        long,
        env = "SDSS_COPY_DESIGN_SDSS6DB",
        value_name = "URI",
        hide_env_values = true
    )]
    pub sdss6db: String,

    /// The cross-match plan of the new catalogids (e.g. `2.0.2`): the `plan` of their
    /// version in `catalogdb.version` in sdss6db. Required, except with `--input`.
    #[arg(long, value_name = "PLAN", required_unless_present = "input")]
    pub xmatch_plan: Option<String>,

    /// The robostrategy plan of the new designs (e.g. `taurus-3`). `design_version_pk` is
    /// set to the pk of the `targetdb.version` entry in sdss6db with this plan and
    /// `robostrategy = true`. NULL if not set.
    #[arg(long, value_name = "PLAN")]
    pub robostrategy_plan: Option<String>,

    /// The `targetdb.field` field_id of the new designs. Each new design is associated
    /// with the field of this field_id and the version of `--robostrategy-plan` (required)
    /// in `targetdb.design_to_field`, with the `exposure` and `field_exposure` of
    /// `--exposure`. Not associated with any field if not set.
    #[arg(long, value_name = "FIELD_ID", requires = "robostrategy_plan")]
    pub field_id: Option<i64>,

    /// The `exposure` and `field_exposure` in `targetdb.design_to_field` of the new
    /// designs, one per new design_id and in the same order: single exposures or inclusive
    /// ranges (e.g. `0-5`). Repeat the option or separate them with commas. If not set,
    /// the new designs get consecutive exposures after the largest exposure of the field
    /// (from 0 if the field has no designs). Requires `--field-id`.
    #[arg(
        long,
        value_name = "EXPOSURES",
        value_delimiter = ',',
        value_parser = parse_exposure_range,
        requires = "field_id"
    )]
    pub exposure: Option<Vec<RangeInclusive<i64>>>,

    /// The `design_mode_label` of the new designs (e.g. `dark_rm`): a `label` in
    /// `targetdb.design_mode` in sdss6db. Left NULL if not set.
    #[arg(long, value_name = "LABEL")]
    pub design_mode: Option<String>,

    /// [OVERWRITES EXISTING ENTRIES] Set `priority` to this value in the `carton_to_target`
    /// entries of the new assignments (including the replaced skies and standards).
    ///
    /// WARNING: this OVERWRITES the priority of EXISTING `carton_to_target` entries,
    /// usually shared with many other designs, which are changed too. The previous values
    /// are not kept.
    #[arg(long, value_name = "PRIORITY")]
    pub priority: Option<i32>,

    /// [OVERWRITES EXISTING ENTRIES] Set `cadence_pk` to the `targetdb.cadence` with this
    /// label (e.g. `bright_1x1_v3`) in the `carton_to_target` entries of the new
    /// assignments (including the replaced skies and standards).
    ///
    /// WARNING: this OVERWRITES the cadence of EXISTING `carton_to_target` entries,
    /// usually shared with many other designs, which are changed too. The previous values
    /// are not kept.
    #[arg(long, value_name = "LABEL")]
    pub cadence: Option<String>,

    /// Leave unassigned the fibres that cannot be matched or replaced (catalogid not
    /// found in `sdss_id_flat`, no suitable `carton_to_target` entry, or no replacement
    /// sky or standard), with a warning, instead of failing.
    #[arg(long)]
    pub allow_unmatched: bool,

    /// Use a `carton_to_target` entry for the other instrument when there is none for
    /// the instrument of the fibre. By default only entries with the same instrument are
    /// considered. Does not apply to skies and standards replaced by position.
    #[arg(long)]
    pub allow_instrument_mismatch: bool,

    /// Also use targets in sdss6db cartons of the `ops_bright` program (bright
    /// neighbours), which are never used otherwise. Applies to the matching and to the
    /// replacement by position. Their `carton_to_target` entries still need an instrument.
    #[arg(long)]
    pub allow_bright_neighbours: bool,

    /// Allow replacing sky and standard fibres by position, with `--sky-cartons` and
    /// `--std-cartons` (at least one is required). Without it no fibre is replaced:
    /// skies and standards are matched like science fibres, and those that can't be
    /// matched are handled according to `--allow-unmatched`.
    #[arg(long)]
    pub allow_replacements: bool,

    /// sdss6db cartons that science fibres (those not assigned to `ops_sky*` or
    /// `ops_std*` cartons) can be assigned to (repeat the option or separate them with
    /// commas). Science fibres whose new catalogid is not in any of them are handled
    /// according to `--allow-unmatched`. Any carton if not set.
    #[arg(long, value_name = "CARTON", value_delimiter = ',')]
    pub science_cartons: Option<Vec<String>>,

    /// sdss6db sky cartons (e.g. `ops_sky_boss_best`) used to replace the sky fibres
    /// (repeat the option or separate them with commas). Each sky fibre is assigned to an
    /// unused sky from these cartons with the same instrument as the fibre, so usually at
    /// least one BOSS and one APOGEE carton should be passed. Skies in the same carton as
    /// the original sky are preferred, then skies in the order given, then the nearest.
    /// Requires `--allow-replacements`. If not set, skies are treated like science
    /// targets (and will not be found in `sdss_id_flat`).
    #[arg(
        long,
        value_name = "CARTON",
        value_delimiter = ',',
        requires = "allow_replacements"
    )]
    pub sky_cartons: Option<Vec<String>>,

    /// Maximum distance, in arcsec, between the original sky and its replacement.
    #[arg(
        long,
        default_value_t = 10.0,
        value_name = "ARCSEC",
        requires = "sky_cartons"
    )]
    pub sky_max_distance: f64,

    /// As `--sky-cartons`, for the standard fibres (assigned to `ops_std*` cartons) and
    /// the sdss6db standard cartons (e.g. `ops_std_apogee`). Requires
    /// `--allow-replacements`. If not set, standards are treated like science targets.
    #[arg(
        long,
        value_name = "CARTON",
        value_delimiter = ',',
        requires = "allow_replacements"
    )]
    pub std_cartons: Option<Vec<String>>,

    /// Maximum distance, in arcsec, between the original standard and its replacement.
    #[arg(
        long,
        default_value_t = 10.0,
        value_name = "ARCSEC",
        requires = "std_cartons"
    )]
    pub std_max_distance: f64,

    /// Write a Parquet file with one row per fibre of the original design, with its
    /// category, status and new assignment, to FILE. The file has everything needed to load
    /// the design again with `--input`.
    #[arg(short, long, value_name = "FILE")]
    pub output: Option<PathBuf>,

    /// Do everything, but roll back the inserts into sdss6db.
    #[arg(short = 'n', long)]
    pub dry_run: bool,

    /// Timeout, in seconds, to establish each database connection.
    #[arg(
        long,
        env = "SDSS_COPY_DESIGN_CONNECT_TIMEOUT",
        default_value_t = 10,
        value_name = "SECONDS"
    )]
    pub connect_timeout: u64,

    /// Show debug output.
    #[arg(long, alias = "verbose", short_alias = 'v')]
    pub debug: bool,
}

/// Parses a design_id (`100`) or an inclusive range of design_ids (`100-200`).
fn parse_id_range(value: &str) -> Result<RangeInclusive<i64>, String> {
    parse_range(value, "design_id", 1)
}

/// Parses an exposure (`3`) or an inclusive range of exposures (`0-5`).
fn parse_exposure_range(value: &str) -> Result<RangeInclusive<i64>, String> {
    parse_range(value, "exposure", 0)
}

/// Parses an integer (`100`) or an inclusive range of integers (`100-200`), all at least
/// `min` (0 or more), called `name` in the errors.
fn parse_range(value: &str, name: &str, min: i64) -> Result<RangeInclusive<i64>, String> {
    let parse = |id: &str| -> Result<i64, String> {
        match id.trim().parse::<i64>() {
            Ok(id) if id >= min => Ok(id),
            _ if min == 0 => Err(format!(
                "invalid {name} {id:?}: must be a non-negative integer"
            )),
            _ => Err(format!(
                "invalid {name} {id:?}: must be a positive integer"
            )),
        }
    };
    match value.split_once('-') {
        Some((first, last)) => {
            let (first, last) = (parse(first)?, parse(last)?);
            if first > last {
                return Err(format!(
                    "invalid range {value:?}: {first} is larger than {last}"
                ));
            }
            Ok(first..=last)
        }
        None => parse(value).map(|id| id..=id),
    }
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    use super::*;

    const URIS: [&str; 4] = ["--sdss5db", "x", "--sdss6db", "y"];
    const PLAN: [&str; 2] = ["--xmatch-plan", "2.0.2"];

    /// Parses the arguments, with the URIs and a cross-match plan.
    fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
        let args = ["sdss-copy-design"]
            .iter()
            .chain(&URIS)
            .chain(&PLAN)
            .chain(args);
        Cli::try_parse_from(args)
    }

    /// Parses the arguments, with the URIs but no cross-match plan.
    fn parse_input(args: &[&str]) -> Result<Cli, clap::Error> {
        let args = ["sdss-copy-design"].iter().chain(&URIS).chain(args);
        Cli::try_parse_from(args)
    }

    #[test]
    fn verify_cli() {
        Cli::command().debug_assert();
    }

    #[test]
    fn defaults() {
        let cli = parse(&["781874", "-N", "1"]).unwrap();
        assert_eq!(cli.design_id, Some(781874));
        assert_eq!(cli.input, None);
        assert_eq!(cli.new_design_ids.len(), 1);
        assert_eq!(cli.new_design_ids[0], 1..=1);
        assert_eq!(cli.xmatch_plan.as_deref(), Some("2.0.2"));
        assert_eq!(cli.robostrategy_plan, None);
        assert_eq!(cli.design_mode, None);
        assert_eq!(cli.field_id, None);
        assert_eq!(cli.exposure, None);
        assert_eq!((cli.priority, cli.cadence), (None, None));
        assert!(!cli.allow_unmatched && !cli.allow_instrument_mismatch && !cli.dry_run);
        assert!(!cli.allow_bright_neighbours);
        assert!(
            parse(&["1", "-N", "2", "--allow-bright-neighbours"])
                .unwrap()
                .allow_bright_neighbours
        );
        assert_eq!(cli.science_cartons, None);
        assert_eq!(cli.sky_cartons, None);
        assert_eq!(cli.sky_max_distance, 10.0);
        assert_eq!(cli.std_max_distance, 10.0);
        assert_eq!(cli.output, None);
    }

    #[test]
    fn lists() {
        let cli = parse(&[
            "1",
            "--new-design-ids",
            "3,10-12",
            "-N",
            "20",
            "--allow-replacements",
            "--sky-cartons",
            "ops_sky_boss_best,ops_sky_apogee_best",
        ])
        .unwrap();
        assert_eq!(cli.new_design_ids, [3..=3, 10..=12, 20..=20]);
        assert_eq!(
            cli.sky_cartons.unwrap(),
            ["ops_sky_boss_best", "ops_sky_apogee_best"]
        );
    }

    #[test]
    fn id_ranges() {
        assert_eq!(parse_id_range("100-200"), Ok(100..=200));
        assert_eq!(parse_id_range("7-7"), Ok(7..=7));
        assert_eq!(parse_id_range("7"), Ok(7..=7));
        for bad in ["", "x", "0", "5-3", "1-", "-3", "1-2-3", "1.5"] {
            assert!(parse_id_range(bad).is_err(), "{bad}");
        }
        assert_eq!(parse_exposure_range("0"), Ok(0..=0));
        assert_eq!(parse_exposure_range("0-3"), Ok(0..=3));
        for bad in ["", "x", "-1", "5-3", "1-", "1.5"] {
            assert!(parse_exposure_range(bad).is_err(), "{bad}");
        }
        // Only one source design.
        assert!(parse(&["1", "2", "-N", "3"]).is_err());
    }

    #[test]
    fn field_id_requires_plan() {
        assert!(parse(&["1", "-N", "2", "--field-id", "210145"]).is_err());
        let cli = parse(&[
            "1",
            "-N",
            "2",
            "--field-id",
            "210145",
            "--robostrategy-plan",
            "taurus-3",
        ])
        .unwrap();
        assert_eq!(cli.field_id, Some(210145));
        assert_eq!(cli.robostrategy_plan.as_deref(), Some("taurus-3"));
    }

    #[test]
    fn new_design_count() {
        let cli = parse(&["1", "--new-design-count", "3"]).unwrap();
        assert_eq!(cli.new_design_count, Some(3));
        assert!(cli.new_design_ids.is_empty());
        assert_eq!(
            parse(&["1", "-N", "2"]).unwrap().new_design_count,
            None
        );
        // Not with --new-design-ids, and at least 1.
        assert!(parse(&["1", "-N", "2", "--new-design-count", "3"]).is_err());
        assert!(parse(&["1", "--new-design-count", "0"]).is_err());
        assert!(parse(&["1", "--new-design-count", "-1"]).is_err());
    }

    #[test]
    fn exposure() {
        let field = ["--field-id", "210145", "--robostrategy-plan", "taurus-3"];
        let cli = parse(
            &[
                &["1", "-N", "2-5", "--exposure", "0,3-4", "--exposure", "9"][..],
                &field,
            ]
            .concat(),
        )
        .unwrap();
        assert_eq!(cli.exposure, Some(vec![0..=0, 3..=4, 9..=9]));
        // Requires --field-id.
        assert!(parse(&["1", "-N", "2", "--exposure", "0"]).is_err());
        assert!(parse(&[&["1", "-N", "2", "--exposure", "-1"][..], &field].concat()).is_err());
    }

    #[test]
    fn input() {
        let cli = Cli::try_parse_from([
            "sdss-copy-design",
            "--sdss6db",
            "y",
            "-i",
            "fibres.parquet",
            "-N",
            "5-6",
            "--priority",
            "3",
            "--design-mode",
            "dark_rm",
        ])
        .unwrap();
        assert_eq!(cli.input, Some(PathBuf::from("fibres.parquet")));
        assert_eq!((cli.design_id, cli.priority), (None, Some(3)));
        assert_eq!(cli.design_mode.as_deref(), Some("dark_rm"));
        // Not with a design_id or the matching options.
        assert!(parse_input(&["1", "-i", "f.parquet", "-N", "5"]).is_err());
        assert!(parse_input(&["-i", "f.parquet", "-N", "5", "--sky-cartons", "a"]).is_err());
        assert!(parse_input(&["-i", "f.parquet", "-N", "5", "--allow-unmatched"]).is_err());
        assert!(parse_input(&["-i", "f.parquet", "-N", "5", "--allow-replacements"]).is_err());
        assert!(parse_input(&["-i", "f.parquet", "-N", "5", "--allow-bright-neighbours"]).is_err());
        assert!(parse(&["-i", "f.parquet", "-N", "5"]).is_err());
        // The defaults of the matching options don't conflict.
        assert!(parse_input(&["-i", "f.parquet", "-N", "5"]).is_ok());
    }

    #[test]
    fn required() {
        assert!(parse(&["-N", "1"]).is_err());
        assert!(parse(&["1"]).is_err());
        // No cross-match plan.
        assert!(parse_input(&["1", "-N", "2"]).is_err());
    }
}
