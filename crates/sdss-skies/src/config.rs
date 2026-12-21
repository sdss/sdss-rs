//! The configuration file of the `mask` command: the catalogues whose sources exclude sky
//! positions, the parameters of the exclusion model, and where the catalogues are read from.
//!
//! ```yaml
//! order: 17                  # HEALPix order of the mask
//! chunk_order: 6             # HEALPix order of the chunks the mask is computed and stored in
//! fibre_radius: APO          # arcsec, or APO (1.0) or LCO (0.654)
//! epoch: 2027.0              # Julian year; the current date if not set
//! margin: 600                # arcsec; largest exclusion radius around a source
//! output: skies_apo.parquet  # can also be given with --output
//!
//! source:                    # where the catalogues are, unless they say otherwise
//!   type: database
//!   uri: postgresql://sdss_user@localhost:7502/sdss5db
//!   schema: catalogdb        # optional; the default
//! # or
//! # source:
//! #   type: hats
//! #   root: /path/to/hats    # HATS collection of a catalogue in <root>/<name>
//! # or
//! # source:
//! #   type: parquet
//! #   root: /path/to/parquet # <root>/<name> (file or directory) or <root>/<name>.parquet
//!
//! catalogues:
//!   gaia_dr3_source:         # built-in defaults, as in target_selection
//!   twomass_psc:
//!     mag_threshold: 13.0    # overrides a default
//!   my_catalogue:            # not built in: ra_column and dec_column are required
//!     ra_column: ra
//!     dec_column: dec
//!     # At most one of these, to read the catalogue from somewhere else than `source`:
//!     table: myschema.my_catalogue      # database table (needs a database source)
//!     # hats_path: /path/to/collection  # HATS collection
//!     # parquet_path: /path/to/files    # Parquet file or directory of Parquet files
//! ```
//!
//! If `catalogues` is not given, all the built-in catalogues are used. `source` is
//! optional if every catalogue has a `hats_path` or `parquet_path`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};

/// Fibre radius at APO, in arcsec.
pub const APO_FIBRE_RADIUS: f64 = 1.0;
/// Fibre radius at LCO, in arcsec.
pub const LCO_FIBRE_RADIUS: f64 = 0.654;

/// Default HEALPix order of the mask.
pub const DEFAULT_ORDER: u8 = 17;
/// Default HEALPix order of the chunks.
pub const DEFAULT_CHUNK_ORDER: u8 = 6;
/// Default margin around each chunk, in arcsec.
pub const DEFAULT_MARGIN: f64 = 600.0;
/// Default database schema of the catalogues.
pub const DEFAULT_SCHEMA: &str = "catalogdb";

/// Largest difference between the mask and chunk orders. A chunk has
/// `4^(order - chunk_order)` pixels, stored as a bitmap of that many bits (32 MiB at 14).
pub const MAX_ORDER_DIFFERENCE: u8 = 14;

/// Known flux units and their AB zero points, as in `target_selection`.
const FLUX_ZERO_POINTS: [(&str, f64); 4] =
    [("nMgy", 22.5), ("Jy", 8.9), ("mJy", 16.4), ("uJy", 23.9)];

/// A validated configuration.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Config {
    pub order: u8,
    pub chunk_order: u8,
    /// Radius around any source in which a position is not a valid sky, in arcsec.
    pub fibre_radius: f64,
    /// Epoch to which the catalogue positions are propagated, as a Julian year. `None`
    /// is the current date.
    pub epoch: Option<f64>,
    /// Sources up to this distance from a chunk, in arcsec, are used to compute its
    /// mask. Must be at least the largest exclusion radius of any source.
    pub margin: f64,
    pub output: Option<PathBuf>,
    pub source: Option<SourceConfig>,
    pub catalogues: Vec<Catalogue>,
}

/// Where the catalogues are read from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
pub enum SourceConfig {
    /// A PostgreSQL database with the `q3c` extension.
    Database {
        /// Connection URI. Not serialised, since it may contain a password.
        #[serde(skip_serializing)]
        uri: String,
        #[serde(default = "default_schema")]
        schema: String,
    },
    /// HATS collections, as written by `hats-rs`.
    Hats { root: Option<PathBuf> },
    /// Parquet files, not partitioned spatially. Each catalogue is read whole into
    /// memory.
    Parquet { root: Option<PathBuf> },
}

fn default_schema() -> String {
    DEFAULT_SCHEMA.to_owned()
}

/// A catalogue whose sources exclude sky positions.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Catalogue {
    pub name: String,
    pub location: Location,
    pub params: CatalogueParams,
}

/// Where a catalogue is read from.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Location {
    /// A table, as `schema.table`, in the database of the source.
    Database(String),
    /// A HATS collection.
    Hats(PathBuf),
    /// A Parquet file or a directory of Parquet files.
    Parquet(PathBuf),
}

/// The parameters of a catalogue, as `CatalogueParams` in `target_selection`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CatalogueParams {
    pub ra_column: String,
    pub dec_column: String,
    pub pmra_column: Option<String>,
    pub pmdec_column: Option<String>,
    pub ref_epoch: Option<RefEpoch>,
    pub mag_column: Option<String>,
    pub radius_column: Option<String>,
    pub is_flux: bool,
    pub flux_unit: String,
    pub mag_threshold: f64,
    pub min_separation: f64,
    pub scale_a: f64,
    pub scale_b: f64,
}

impl CatalogueParams {
    /// Whether the catalogue positions are propagated with proper motions.
    pub fn has_pm(&self) -> bool {
        self.pmra_column.is_some()
    }

    /// The AB zero point of `flux_unit`, if known.
    pub fn flux_zero_point(&self) -> Option<f64> {
        FLUX_ZERO_POINTS
            .iter()
            .find(|(unit, _)| *unit == self.flux_unit)
            .map(|(_, zpt)| *zpt)
    }
}

/// The reference epoch of the proper motions: a Julian year, or a column with it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RefEpoch {
    Year(f64),
    Column(String),
}

/// The fibre radius as written: arcsec or the name of an observatory.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
enum RawFibreRadius {
    Arcsec(f64),
    Name(String),
}

/// Parses a fibre radius in arcsec, or `APO` or `LCO` (case-insensitive).
pub fn parse_fibre_radius(text: &str) -> Result<f64, String> {
    let text = text.trim();
    let radius = match text.to_ascii_uppercase().as_str() {
        "APO" => APO_FIBRE_RADIUS,
        "LCO" => LCO_FIBRE_RADIUS,
        _ => f64::from_str(text)
            .map_err(|_| format!("invalid fibre radius {text:?}: expected arcsec, APO or LCO"))?,
    };
    if !(radius.is_finite() && radius >= 0.0) {
        return Err(format!("fibre radius must be >= 0, not {radius}"));
    }
    Ok(radius)
}

/// The file as written, before validation.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConfig {
    order: Option<u8>,
    chunk_order: Option<u8>,
    fibre_radius: Option<RawFibreRadius>,
    epoch: Option<f64>,
    margin: Option<f64>,
    output: Option<PathBuf>,
    source: Option<SourceConfig>,
    catalogues: Option<BTreeMap<String, Option<RawParams>>>,
}

/// The parameters of a catalogue as written; unset fields take the built-in defaults.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawParams {
    table: Option<String>,
    hats_path: Option<PathBuf>,
    parquet_path: Option<PathBuf>,
    ra_column: Option<String>,
    dec_column: Option<String>,
    pmra_column: Option<String>,
    pmdec_column: Option<String>,
    ref_epoch: Option<RefEpoch>,
    mag_column: Option<String>,
    radius_column: Option<String>,
    is_flux: Option<bool>,
    flux_unit: Option<String>,
    mag_threshold: Option<f64>,
    min_separation: Option<f64>,
    scale_a: Option<f64>,
    scale_b: Option<f64>,
}

impl RawParams {
    /// Sets the fields of `other` on top of these.
    fn merge(mut self, other: Self) -> Self {
        macro_rules! merge {
            ($($field:ident),*) => {
                $(if other.$field.is_some() { self.$field = other.$field; })*
            };
        }
        merge!(
            table,
            hats_path,
            parquet_path,
            ra_column,
            dec_column,
            pmra_column,
            pmdec_column,
            ref_epoch,
            mag_column,
            radius_column,
            is_flux,
            flux_unit,
            mag_threshold,
            min_separation,
            scale_a,
            scale_b
        );
        self
    }
}

/// Names of the built-in catalogues, as `DEFAULT_CATALOGUE_PARAMS` in `target_selection`.
pub const DEFAULT_CATALOGUES: [&str; 7] = [
    "twomass_psc",
    "gaia_dr2_source",
    "gaia_dr3_source",
    "panstarrs1",
    "legacy_survey_dr8",
    "tycho2",
    "twomass_xsc",
];

/// The built-in parameters of a catalogue, if it has them.
fn default_params(name: &str) -> Option<RawParams> {
    let columns = |ra: &str, dec: &str| RawParams {
        ra_column: Some(ra.to_owned()),
        dec_column: Some(dec.to_owned()),
        ..Default::default()
    };
    let pm = |params: RawParams, pmra: &str, pmdec: &str, epoch: RefEpoch| RawParams {
        pmra_column: Some(pmra.to_owned()),
        pmdec_column: Some(pmdec.to_owned()),
        ref_epoch: Some(epoch),
        ..params
    };
    let mag = |params: RawParams, column: &str| RawParams {
        mag_column: Some(column.to_owned()),
        ..params
    };
    let flux = |params: RawParams, column: &str, unit: &str| RawParams {
        mag_column: Some(column.to_owned()),
        is_flux: Some(true),
        flux_unit: Some(unit.to_owned()),
        ..params
    };

    let params = match name {
        "twomass_psc" => mag(columns("ra", "decl"), "h_m"),
        "gaia_dr2_source" => mag(
            pm(
                columns("ra", "dec"),
                "pmra",
                "pmdec",
                RefEpoch::Year(2015.5),
            ),
            "phot_g_mean_mag",
        ),
        "gaia_dr3_source" => mag(
            pm(
                columns("ra", "dec"),
                "pmra",
                "pmdec",
                RefEpoch::Year(2016.0),
            ),
            "phot_g_mean_mag",
        ),
        "panstarrs1" => flux(columns("ra", "dec"), "r_stk_psf_flux", "Jy"),
        "legacy_survey_dr8" => flux(
            pm(
                columns("ra", "dec"),
                "pmra",
                "pmdec",
                RefEpoch::Column("ref_epoch".to_owned()),
            ),
            "flux_r",
            "nMgy",
        ),
        "tycho2" => mag(
            pm(
                columns("ramdeg", "demdeg"),
                "pmra",
                "pmde",
                RefEpoch::Year(2000.0),
            ),
            "vtmag",
        ),
        "twomass_xsc" => RawParams {
            radius_column: Some("r_ext".to_owned()),
            ..columns("ra", "decl")
        },
        _ => return None,
    };
    Some(params)
}

impl Config {
    /// Reads and validates a configuration file.
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("failed to read {}", path.display()))?;
        Self::parse(&text).with_context(|| format!("invalid configuration in {}", path.display()))
    }

    /// Parses and validates a configuration. All the problems found are reported
    /// together.
    pub fn parse(text: &str) -> anyhow::Result<Self> {
        let raw: RawConfig = serde_norway::from_str(text)?;
        let mut errors = Vec::new();

        let order = raw.order.unwrap_or(DEFAULT_ORDER);
        let chunk_order = raw.chunk_order.unwrap_or(DEFAULT_CHUNK_ORDER);
        errors.extend(check_orders(order, chunk_order));

        let fibre_radius = match raw.fibre_radius {
            None => APO_FIBRE_RADIUS,
            Some(RawFibreRadius::Arcsec(radius)) => parse_fibre_radius(&radius.to_string())
                .unwrap_or_else(|err| {
                    errors.push(err);
                    radius
                }),
            Some(RawFibreRadius::Name(name)) => parse_fibre_radius(&name).unwrap_or_else(|err| {
                errors.push(err);
                0.0
            }),
        };

        if let Some(epoch) = raw.epoch
            && !epoch.is_finite()
        {
            errors.push(format!("invalid epoch {epoch}"));
        }

        let margin = raw.margin.unwrap_or(DEFAULT_MARGIN);
        if !(margin.is_finite() && margin >= 0.0) {
            errors.push(format!("margin must be >= 0, not {margin}"));
        }

        if let Some(SourceConfig::Database { uri, .. }) = &raw.source
            && uri.trim().is_empty()
        {
            errors.push("source: uri is empty".to_owned());
        }

        let raw_catalogues = raw.catalogues.unwrap_or_else(|| {
            DEFAULT_CATALOGUES
                .iter()
                .map(|name| ((*name).to_owned(), None))
                .collect()
        });
        if raw_catalogues.is_empty() {
            errors.push("no catalogues".to_owned());
        }

        let mut catalogues = Vec::new();
        for (name, params) in raw_catalogues {
            match Catalogue::from_raw(
                &name,
                params.unwrap_or_default(),
                raw.source.as_ref(),
            ) {
                Ok(catalogue) => catalogues.push(catalogue),
                Err(err) => errors.push(format!("catalogues.{name}: {err}")),
            }
        }

        if !errors.is_empty() {
            bail!("{}", errors.join("\n"));
        }
        Ok(Self {
            order,
            chunk_order,
            fibre_radius,
            epoch: raw.epoch,
            margin,
            output: raw.output,
            source: raw.source,
            catalogues,
        })
    }
}

impl Config {
    /// Replaces the orders of the mask and the chunks, if given, and checks them.
    pub fn set_orders(&mut self, order: Option<u8>, chunk_order: Option<u8>) -> anyhow::Result<()> {
        let order = order.unwrap_or(self.order);
        let chunk_order = chunk_order.unwrap_or(self.chunk_order);
        let errors = check_orders(order, chunk_order);
        if !errors.is_empty() {
            bail!("{}", errors.join("\n"));
        }
        self.order = order;
        self.chunk_order = chunk_order;
        Ok(())
    }
}

/// The problems with the orders of the mask and the chunks.
fn check_orders(order: u8, chunk_order: u8) -> Vec<String> {
    let mut errors = Vec::new();
    if order > cdshealpix::DEPTH_MAX {
        errors.push(format!(
            "order must be <= {}, not {order}",
            cdshealpix::DEPTH_MAX
        ));
    }
    if chunk_order > order {
        errors.push(format!(
            "chunk_order ({chunk_order}) must be <= order ({order})"
        ));
    } else if order - chunk_order > MAX_ORDER_DIFFERENCE {
        errors.push(format!(
            "order - chunk_order must be <= {MAX_ORDER_DIFFERENCE}, not {}",
            order - chunk_order
        ));
    }
    errors
}

impl Catalogue {
    /// Validates a catalogue. `source` is the default location of the catalogues.
    fn from_raw(
        name: &str,
        params: RawParams,
        source: Option<&SourceConfig>,
    ) -> Result<Self, String> {
        if name.trim().is_empty() {
            return Err("empty catalogue name".to_owned());
        }
        let params = match default_params(name) {
            Some(defaults) => defaults.merge(params),
            None => params,
        };

        let required = |value: Option<String>, field: &str| {
            value
                .filter(|value| !value.trim().is_empty())
                .ok_or_else(|| format!("{field} is required for a catalogue without defaults"))
        };
        let ra_column = required(params.ra_column, "ra_column")?;
        let dec_column = required(params.dec_column, "dec_column")?;

        if params.pmra_column.is_some() != params.pmdec_column.is_some() {
            return Err("both pmra_column and pmdec_column must be set".to_owned());
        }
        if params.pmra_column.is_some() && params.ref_epoch.is_none() {
            return Err("ref_epoch must be set if pmra_column is set".to_owned());
        }

        let location = location(
            name,
            params.table,
            params.hats_path,
            params.parquet_path,
            source,
        )?;

        let params = CatalogueParams {
            ra_column,
            dec_column,
            pmra_column: params.pmra_column,
            pmdec_column: params.pmdec_column,
            ref_epoch: params.ref_epoch,
            mag_column: params.mag_column,
            radius_column: params.radius_column,
            is_flux: params.is_flux.unwrap_or(false),
            flux_unit: params.flux_unit.unwrap_or_else(|| "nMgy".to_owned()),
            mag_threshold: params.mag_threshold.unwrap_or(14.0),
            min_separation: params.min_separation.unwrap_or(5.0),
            scale_a: params.scale_a.unwrap_or(0.2),
            scale_b: params.scale_b.unwrap_or(1.5),
        };
        if params.is_flux && params.flux_zero_point().is_none() {
            let known: Vec<&str> = FLUX_ZERO_POINTS.iter().map(|(unit, _)| *unit).collect();
            return Err(format!(
                "unknown flux_unit {:?} (known: {})",
                params.flux_unit,
                known.join(", ")
            ));
        }
        for (field, value) in [
            ("mag_threshold", params.mag_threshold),
            ("min_separation", params.min_separation),
            ("scale_a", params.scale_a),
            ("scale_b", params.scale_b),
        ] {
            if !value.is_finite() {
                return Err(format!("{field} must be finite"));
            }
        }
        if params.min_separation < 0.0 {
            return Err("min_separation must be >= 0".to_owned());
        }
        if params.scale_a == 0.0 {
            return Err("scale_a must not be 0".to_owned());
        }

        Ok(Self {
            name: name.to_owned(),
            location,
            params,
        })
    }
}

/// The location of a catalogue: the one it gives, or the default of `source`.
fn location(
    name: &str,
    table: Option<String>,
    hats_path: Option<PathBuf>,
    parquet_path: Option<PathBuf>,
    source: Option<&SourceConfig>,
) -> Result<Location, String> {
    let given = [table.is_some(), hats_path.is_some(), parquet_path.is_some()];
    if given.iter().filter(|&&given| given).count() > 1 {
        return Err("only one of table, hats_path and parquet_path can be set".to_owned());
    }
    if let Some(path) = hats_path {
        return Ok(Location::Hats(path));
    }
    if let Some(path) = parquet_path {
        return Ok(Location::Parquet(path));
    }

    match (source, table) {
        (Some(SourceConfig::Database { .. }), Some(table)) if table.trim().is_empty() => {
            Err("table is empty".to_owned())
        }
        (Some(SourceConfig::Database { .. }), Some(table)) => Ok(Location::Database(table)),
        (Some(SourceConfig::Database { schema, .. }), None) => {
            Ok(Location::Database(format!("{schema}.{name}")))
        }
        (_, Some(_)) => Err("table needs a database source".to_owned()),
        (Some(SourceConfig::Hats { root: Some(root) }), None) => {
            Ok(Location::Hats(root.join(name)))
        }
        (Some(SourceConfig::Parquet { root: Some(root) }), None) => {
            Ok(Location::Parquet(root.join(name)))
        }
        (Some(SourceConfig::Hats { root: None }), None) => {
            Err("hats_path is required if the HATS source has no root".to_owned())
        }
        (Some(SourceConfig::Parquet { root: None }), None) => {
            Err("parquet_path is required if the Parquet source has no root".to_owned())
        }
        (None, None) => Err(
            "no source: set hats_path or parquet_path, or a source for all catalogues".to_owned(),
        ),
    }
}

/// Connection URI written by [`generate`], to be edited.
pub const GENERATED_URI: &str = "postgresql://sdss_user@localhost:5432/sdss5db";

/// A configuration, read from a database, for the built-in catalogues `names`, with all
/// their parameters set to the defaults.
pub fn generate(names: &[String]) -> anyhow::Result<String> {
    use serde_norway::{Mapping, Value};

    if names.is_empty() {
        bail!("no catalogues");
    }
    let mut catalogues = Mapping::new();
    let mut unknown = Vec::new();
    for name in names {
        let name = name.trim();
        let Some(defaults) = default_params(name) else {
            unknown.push(name);
            continue;
        };
        if catalogues.contains_key(name) {
            bail!("catalogue {name} is listed more than once");
        }
        let source = SourceConfig::Database {
            uri: GENERATED_URI.to_owned(),
            schema: default_schema(),
        };
        let catalogue = Catalogue::from_raw(name, defaults, Some(&source))
            .map_err(|err| anyhow::anyhow!("{name}: {err}"))?;
        // Unset parameters (e.g. the columns a catalogue does not have) are left out.
        let Value::Mapping(params) = serde_norway::to_value(&catalogue.params)? else {
            bail!("unexpected parameters for {name}");
        };
        let params: Mapping = params
            .into_iter()
            .filter(|(_, value)| !value.is_null())
            .collect();
        catalogues.insert(name.into(), Value::Mapping(params));
    }
    if !unknown.is_empty() {
        bail!(
            "no default parameters for {} (built-in catalogues: {})",
            unknown.join(", "),
            DEFAULT_CATALOGUES.join(", ")
        );
    }

    let mut source = Mapping::new();
    source.insert("type".into(), "database".into());
    source.insert("uri".into(), GENERATED_URI.into());
    source.insert("schema".into(), DEFAULT_SCHEMA.into());

    let mut config = Mapping::new();
    config.insert("order".into(), DEFAULT_ORDER.into());
    config.insert("chunk_order".into(), DEFAULT_CHUNK_ORDER.into());
    config.insert("fibre_radius".into(), "APO".into());
    config.insert("margin".into(), DEFAULT_MARGIN.into());
    config.insert("source".into(), Value::Mapping(source));
    config.insert("catalogues".into(), Value::Mapping(catalogues));

    let body = serde_norway::to_string(&Value::Mapping(config))?;
    Ok(format!(
        "# Configuration for sdss-skies mask, generated by sdss-skies v{}.\n\
         # Edit the database uri. Optional: epoch (Julian year; default the current date)\n\
         # and output (the output file; or use --output). See config.example.yaml.\n{body}",
        env!("CARGO_PKG_VERSION")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const DATABASE: &str = "source:\n  type: database\n  uri: postgresql://localhost/db\n";

    #[test]
    fn defaults() {
        let config = Config::parse(DATABASE).unwrap();
        assert_eq!(config.order, DEFAULT_ORDER);
        assert_eq!(config.chunk_order, DEFAULT_CHUNK_ORDER);
        assert_eq!(config.fibre_radius, APO_FIBRE_RADIUS);
        assert_eq!(config.margin, DEFAULT_MARGIN);
        assert_eq!(config.epoch, None);
        assert_eq!(config.catalogues.len(), DEFAULT_CATALOGUES.len());

        let gaia = config
            .catalogues
            .iter()
            .find(|catalogue| catalogue.name == "gaia_dr3_source")
            .unwrap();
        assert_eq!(
            gaia.location,
            Location::Database("catalogdb.gaia_dr3_source".to_owned())
        );
        assert_eq!(
            gaia.params.ref_epoch,
            Some(RefEpoch::Year(2016.0))
        );
        assert_eq!(
            gaia.params.mag_column.as_deref(),
            Some("phot_g_mean_mag")
        );
        assert!(gaia.params.has_pm());

        let ls = config
            .catalogues
            .iter()
            .find(|catalogue| catalogue.name == "legacy_survey_dr8")
            .unwrap();
        assert_eq!(
            ls.params.ref_epoch,
            Some(RefEpoch::Column("ref_epoch".to_owned()))
        );
        assert_eq!(ls.params.flux_zero_point(), Some(22.5));
    }

    #[test]
    fn overrides_and_custom_catalogue() {
        let text = format!(
            "{DATABASE}order: 15\nchunk_order: 5\nfibre_radius: LCO\nepoch: 2027\n\
             catalogues:\n  twomass_psc:\n    mag_threshold: 13\n  \
             mine:\n    ra_column: ra\n    dec_column: dec\n    table: s.mine\n"
        );
        let config = Config::parse(&text).unwrap();
        assert_eq!(config.order, 15);
        assert_eq!(config.chunk_order, 5);
        assert_eq!(config.fibre_radius, LCO_FIBRE_RADIUS);
        assert_eq!(config.epoch, Some(2027.0));
        assert_eq!(config.catalogues.len(), 2);

        let mine = &config.catalogues[0];
        assert_eq!(mine.name, "mine");
        assert_eq!(
            mine.location,
            Location::Database("s.mine".to_owned())
        );
        assert_eq!(mine.params.mag_column, None);

        let tmass = &config.catalogues[1];
        assert_eq!(tmass.params.mag_threshold, 13.0);
        assert_eq!(tmass.params.dec_column, "decl");
    }

    #[test]
    fn locations() {
        let text = "source:\n  type: hats\n  root: /hats\n\
                    catalogues:\n  tycho2:\n  gaia_dr3_source:\n    hats_path: /other/gaia\n  \
                    twomass_xsc:\n    parquet_path: /pq/xsc.parquet\n";
        let config = Config::parse(text).unwrap();
        let locations: Vec<&Location> = config.catalogues.iter().map(|c| &c.location).collect();
        assert_eq!(
            locations,
            [
                &Location::Hats(PathBuf::from("/other/gaia")),
                &Location::Parquet(PathBuf::from("/pq/xsc.parquet")),
                &Location::Hats(PathBuf::from("/hats/tycho2")),
            ]
        );

        let text = "source:\n  type: parquet\n  root: /pq\ncatalogues:\n  tycho2:\n";
        let config = Config::parse(text).unwrap();
        assert_eq!(
            config.catalogues[0].location,
            Location::Parquet(PathBuf::from("/pq/tycho2"))
        );

        // Without a source, every catalogue needs its own location.
        let text = "catalogues:\n  tycho2:\n    parquet_path: /pq/t\n";
        assert!(Config::parse(text).is_ok());

        for (text, expected) in [
            (
                "source:\n  type: hats\ncatalogues:\n  tycho2:\n",
                "hats_path is required",
            ),
            ("catalogues:\n  tycho2:\n", "no source"),
            (
                "source:\n  type: hats\n  root: /h\ncatalogues:\n  tycho2:\n    table: a.b\n",
                "table needs a database source",
            ),
            (
                "catalogues:\n  tycho2:\n    hats_path: /a\n    parquet_path: /b\n",
                "only one of",
            ),
        ] {
            let err = Config::parse(text).unwrap_err().to_string();
            assert!(err.contains(expected), "{err}");
        }
    }

    #[test]
    fn errors_are_collected() {
        let text = format!(
            "{DATABASE}order: 10\nchunk_order: 11\nfibre_radius: KPNO\n\
             catalogues:\n  mine:\n    ra_column: ra\n  \
             tycho2:\n    is_flux: true\n    flux_unit: erg\n"
        );
        let err = Config::parse(&text).unwrap_err().to_string();
        assert!(
            err.contains("chunk_order (11) must be <= order (10)"),
            "{err}"
        );
        assert!(err.contains("invalid fibre radius"), "{err}");
        assert!(
            err.contains("catalogues.mine: dec_column is required"),
            "{err}"
        );
        assert!(
            err.contains("catalogues.tycho2: unknown flux_unit"),
            "{err}"
        );
    }

    #[test]
    fn pm_columns_must_be_paired() {
        let text = format!(
            "{DATABASE}catalogues:\n  mine:\n    ra_column: ra\n    dec_column: dec\n    \
             pmra_column: pmra\n"
        );
        let err = Config::parse(&text).unwrap_err().to_string();
        assert!(
            err.contains("both pmra_column and pmdec_column"),
            "{err}"
        );

        let text = format!(
            "{DATABASE}catalogues:\n  mine:\n    ra_column: ra\n    dec_column: dec\n    \
             pmra_column: pmra\n    pmdec_column: pmdec\n"
        );
        let err = Config::parse(&text).unwrap_err().to_string();
        assert!(err.contains("ref_epoch must be set"), "{err}");
    }

    #[test]
    fn unknown_fields_are_rejected() {
        let text = format!("{DATABASE}catalogues:\n  tycho2:\n    mag_treshold: 12\n");
        assert!(Config::parse(&text).is_err());
        let text = format!("{DATABASE}ordr: 12\n");
        assert!(Config::parse(&text).is_err());
    }

    #[test]
    fn example() {
        let config = Config::parse(include_str!("../config.example.yaml")).unwrap();
        assert_eq!(config.catalogues.len(), DEFAULT_CATALOGUES.len());
        assert_eq!(
            config.output,
            Some(PathBuf::from("skies_apo_o17.parquet"))
        );
    }

    #[test]
    fn generated() {
        let names: Vec<String> = DEFAULT_CATALOGUES.iter().map(|&n| n.to_owned()).collect();
        let text = generate(&names).unwrap();
        let config = Config::parse(&text).unwrap();
        let defaults = Config::parse(DATABASE).unwrap();
        assert_eq!(
            config.source,
            Some(SourceConfig::Database {
                uri: GENERATED_URI.to_owned(),
                schema: DEFAULT_SCHEMA.to_owned(),
            })
        );
        assert_eq!(config.catalogues, defaults.catalogues);
        assert_eq!(
            (
                config.order,
                config.chunk_order,
                config.fibre_radius,
                config.margin
            ),
            (
                defaults.order,
                defaults.chunk_order,
                defaults.fibre_radius,
                defaults.margin
            )
        );
        // Parameters are written in order, and unset ones are left out.
        assert!(text.contains("  tycho2:\n    ra_column: ramdeg\n    dec_column: demdeg\n"));
        assert!(!text.contains("null"));

        let text = generate(&["tycho2".to_owned(), " gaia_dr3_source".to_owned()]).unwrap();
        let names: Vec<String> = Config::parse(&text)
            .unwrap()
            .catalogues
            .into_iter()
            .map(|c| c.name)
            .collect();
        assert_eq!(names, ["gaia_dr3_source", "tycho2"]);
    }

    #[test]
    fn generate_errors() {
        let err = generate(&["tycho2".to_owned(), "mine".to_owned()]).unwrap_err();
        assert!(
            err.to_string().contains("no default parameters for mine"),
            "{err}"
        );
        let err = generate(&["tycho2".to_owned(), "tycho2".to_owned()]).unwrap_err();
        assert!(
            err.to_string().contains("more than once"),
            "{err}"
        );
        assert!(generate(&[]).is_err());
    }

    #[test]
    fn set_orders() {
        let mut config = Config::parse(DATABASE).unwrap();
        config.set_orders(Some(12), Some(4)).unwrap();
        assert_eq!((config.order, config.chunk_order), (12, 4));
        assert!(config.set_orders(Some(30), None).is_err());
        assert!(config.set_orders(Some(20), Some(2)).is_err());
        assert_eq!((config.order, config.chunk_order), (12, 4));
    }

    #[test]
    fn fibre_radius() {
        assert_eq!(parse_fibre_radius("apo"), Ok(APO_FIBRE_RADIUS));
        assert_eq!(parse_fibre_radius("LCO"), Ok(LCO_FIBRE_RADIUS));
        assert_eq!(parse_fibre_radius("1.5"), Ok(1.5));
        assert!(parse_fibre_radius("-1").is_err());
        assert!(parse_fibre_radius("big").is_err());
    }
}
