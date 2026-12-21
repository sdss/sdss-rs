//! Catalogue rows and the exclusion discs around them.
//!
//! This follows `target_selection`: a position is not a valid sky if it is within the
//! fibre radius of any source (or, with [`PixelRule::Overlap`](crate::config::PixelRule),
//! in the pixel that contains it), or within the minimum separation of a bright source.
//! For a catalogue with a magnitude (or flux) column, bright sources are those with
//! `mag <= mag_threshold`, and their minimum separation is
//! `min_separation + (mag_threshold - mag)^scale_b / scale_a`. For a catalogue with a
//! radius column, every source is bright and excluded within
//! `max(radius, min_separation)`. In a catalogue with neither, every source is bright.

use crate::config::{CatalogueParams, RefEpoch};

/// Milliarcseconds per degree.
const MAS_PER_DEG: f64 = 3_600_000.0;

/// The columns of the rows read from a catalogue, with `NaN` for nulls. Only the
/// columns the catalogue parameters ask for are present.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Rows {
    pub ra: Vec<f64>,
    pub dec: Vec<f64>,
    pub pmra: Option<Vec<f64>>,
    pub pmdec: Option<Vec<f64>>,
    /// Reference epoch of each row, if read from a column.
    pub ref_epoch: Option<Vec<f64>>,
    /// Magnitude or flux, as in the catalogue.
    pub mag: Option<Vec<f64>>,
    pub radius: Option<Vec<f64>>,
}

impl Rows {
    pub fn len(&self) -> usize {
        self.ra.len()
    }

    /// The names of the columns to read for a catalogue, in the order of
    /// [`Rows::from_columns`].
    pub fn columns(params: &CatalogueParams) -> Vec<&str> {
        let mut columns = vec![params.ra_column.as_str(), params.dec_column.as_str()];
        if let (Some(pmra), Some(pmdec)) = (&params.pmra_column, &params.pmdec_column) {
            columns.push(pmra);
            columns.push(pmdec);
            if let Some(RefEpoch::Column(column)) = &params.ref_epoch {
                columns.push(column);
            }
        }
        if let Some(column) = &params.mag_column {
            columns.push(column);
        }
        if let Some(column) = &params.radius_column {
            columns.push(column);
        }
        columns
    }

    /// Builds the rows from the columns listed by [`Rows::columns`], in that order.
    pub fn from_columns(params: &CatalogueParams, columns: Vec<Vec<f64>>) -> Self {
        let mut columns = columns.into_iter();
        let mut next = || columns.next().expect("missing column");
        let ra = next();
        let dec = next();
        let (pmra, pmdec, ref_epoch) = if params.has_pm() {
            let pmra = next();
            let pmdec = next();
            let ref_epoch = matches!(params.ref_epoch, Some(RefEpoch::Column(_))).then(&mut next);
            (Some(pmra), Some(pmdec), ref_epoch)
        } else {
            (None, None, None)
        };
        let mag = params.mag_column.is_some().then(&mut next);
        let radius = params.radius_column.is_some().then(&mut next);
        Self {
            ra,
            dec,
            pmra,
            pmdec,
            ref_epoch,
            mag,
            radius,
        }
    }

    /// The rows for which `keep` is true.
    pub fn filter(&self, keep: impl Fn(usize) -> bool) -> Self {
        self.take((0..self.len()).filter(|&i| keep(i)))
    }

    /// The rows at `indices`, in that order.
    pub fn take(&self, indices: impl IntoIterator<Item = usize>) -> Self {
        let indices: Vec<usize> = indices.into_iter().collect();
        let take = |column: &Vec<f64>| indices.iter().map(|&i| column[i]).collect();
        let take_opt = |column: &Option<Vec<f64>>| column.as_ref().map(take);
        Self {
            ra: take(&self.ra),
            dec: take(&self.dec),
            pmra: take_opt(&self.pmra),
            pmdec: take_opt(&self.pmdec),
            ref_epoch: take_opt(&self.ref_epoch),
            mag: take_opt(&self.mag),
            radius: take_opt(&self.radius),
        }
    }

    /// Appends the rows of `other`, which must have the same columns.
    pub fn extend(&mut self, other: Self) {
        fn append(a: &mut Option<Vec<f64>>, b: Option<Vec<f64>>) {
            if let (Some(a), Some(b)) = (a.as_mut(), b) {
                a.extend(b);
            }
        }
        self.ra.extend(other.ra);
        self.dec.extend(other.dec);
        append(&mut self.pmra, other.pmra);
        append(&mut self.pmdec, other.pmdec);
        append(&mut self.ref_epoch, other.ref_epoch);
        append(&mut self.mag, other.mag);
        append(&mut self.radius, other.radius);
    }
}

/// A disc around a source in which no position is a valid sky.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Exclusion {
    /// Right ascension in radians, at the epoch of the mask.
    pub lon: f64,
    /// Declination in radians, at the epoch of the mask.
    pub lat: f64,
    /// Radius in arcsec: the fibre radius, or the minimum separation of a bright source
    /// if larger.
    pub radius: f64,
    /// Whether the source is bright, so that it excludes more than the fibre radius (or
    /// the pixel that contains it).
    pub bright: bool,
    /// Magnitude of the source (converted from flux if needed), or `NaN` if the catalogue
    /// has no magnitude column or it is null.
    pub mag: f64,
}

/// The exclusion discs around the sources in `rows`, with positions propagated to
/// `epoch` (Julian year). Rows without a valid position are skipped.
pub fn exclusions(
    params: &CatalogueParams,
    rows: &Rows,
    epoch: f64,
    fibre_radius: f64,
) -> Vec<Exclusion> {
    let zero_point = params.flux_zero_point();
    let mut out = Vec::with_capacity(rows.len());

    for i in 0..rows.len() {
        let (mut ra, mut dec) = (rows.ra[i], rows.dec[i]);
        if !(ra.is_finite() && dec.is_finite()) {
            continue;
        }

        if let (Some(pmra), Some(pmdec)) = (&rows.pmra, &rows.pmdec) {
            let ref_epoch = match &params.ref_epoch {
                Some(RefEpoch::Year(year)) => *year,
                _ => rows.ref_epoch.as_ref().map_or(f64::NAN, |epochs| epochs[i]),
            };
            let delta = epoch - ref_epoch;
            if delta.is_finite() {
                let pmra = finite_or_zero(pmra[i]) / MAS_PER_DEG;
                let pmdec = finite_or_zero(pmdec[i]) / MAS_PER_DEG;
                ra += pmra * delta / dec.to_radians().cos();
                dec += pmdec * delta;
            }
            ra = ra.rem_euclid(360.0);
            dec = dec.clamp(-90.0, 90.0);
            if !ra.is_finite() {
                // pmra / cos(dec) at the poles.
                ra = rows.ra[i];
            }
        }

        let mag = rows.mag.as_ref().map(|mags| {
            let value = mags[i];
            match (params.is_flux, zero_point) {
                (true, Some(zpt)) if value > 0.0 => zpt - 2.5 * value.log10(),
                (true, _) => f64::NAN,
                (false, _) => value,
            }
        });

        // Sources without a magnitude column are all "bright"; a null magnitude is not.
        let bright = mag.is_none_or(|mag| mag <= params.mag_threshold);
        let mut radius = fibre_radius;
        if bright {
            let min_sep = match (&rows.radius, mag) {
                (Some(radii), _) if radii[i].is_finite() => radii[i].max(params.min_separation),
                (Some(_), _) | (None, None) => params.min_separation,
                (None, Some(mag)) => {
                    params.min_separation
                        + (params.mag_threshold - mag).powf(params.scale_b) / params.scale_a
                }
            };
            if min_sep.is_finite() {
                radius = radius.max(min_sep);
            }
        }

        out.push(Exclusion {
            lon: ra.to_radians(),
            lat: dec.to_radians(),
            radius,
            bright,
            mag: mag.unwrap_or(f64::NAN),
        });
    }

    out
}

fn finite_or_zero(value: f64) -> f64 {
    if value.is_finite() { value } else { 0.0 }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    fn params(name: &str) -> CatalogueParams {
        let config = Config::parse(&format!(
            "source:\n  type: database\n  uri: x\ncatalogues:\n  {name}:\n"
        ))
        .unwrap();
        config.catalogues[0].params.clone()
    }

    fn rows(ra: f64, dec: f64) -> Rows {
        Rows {
            ra: vec![ra],
            dec: vec![dec],
            ..Default::default()
        }
    }

    #[test]
    fn columns_round_trip() {
        let params = params("legacy_survey_dr8");
        let columns = Rows::columns(&params);
        assert_eq!(
            columns,
            ["ra", "dec", "pmra", "pmdec", "ref_epoch", "flux_r"]
        );
        let values: Vec<Vec<f64>> = (0..columns.len()).map(|i| vec![i as f64]).collect();
        let rows = Rows::from_columns(&params, values);
        assert_eq!(rows.ref_epoch, Some(vec![4.0]));
        assert_eq!(rows.mag, Some(vec![5.0]));
        assert_eq!(rows.radius, None);
    }

    #[test]
    fn magnitude_radius() {
        let params = params("twomass_psc");
        let mut rows = rows(10.0, 20.0);
        rows.mag = Some(vec![10.0]);
        let discs = exclusions(&params, &rows, 2027.0, 1.0);
        let expected = 5.0 + 4.0_f64.powf(1.5) / 0.2;
        assert!((discs[0].radius - expected).abs() < 1e-9);
        assert!((discs[0].lon - 10.0_f64.to_radians()).abs() < 1e-15);
        assert_eq!(discs[0].mag, 10.0);
        assert!(discs[0].bright);

        // Faint and null magnitudes only exclude the fibre radius.
        for mag in [15.0, f64::NAN] {
            let mut rows = rows.clone();
            rows.mag = Some(vec![mag]);
            let disc = exclusions(&params, &rows, 2027.0, 0.654)[0];
            assert_eq!(disc.radius, 0.654);
            assert!(!disc.bright);
        }
    }

    #[test]
    fn flux_radius() {
        let params = params("panstarrs1");
        let mut rows = rows(10.0, 20.0);
        // 10 mag in Jy (zero point 8.9).
        rows.mag = Some(vec![10.0_f64.powf((8.9 - 10.0) / 2.5)]);
        let disc = exclusions(&params, &rows, 2027.0, 1.0)[0];
        assert!((disc.radius - (5.0 + 4.0_f64.powf(1.5) / 0.2)).abs() < 1e-6);
        assert!((disc.mag - 10.0).abs() < 1e-9);

        rows.mag = Some(vec![-1.0]);
        assert_eq!(
            exclusions(&params, &rows, 2027.0, 1.0)[0].radius,
            1.0
        );
    }

    #[test]
    fn radius_column() {
        let params = params("twomass_xsc");
        let mut rows = rows(10.0, 20.0);
        rows.radius = Some(vec![30.0]);
        let disc = exclusions(&params, &rows, 2027.0, 1.0)[0];
        assert_eq!(disc.radius, 30.0);
        assert!(disc.mag.is_nan());
        rows.radius = Some(vec![2.0]);
        assert_eq!(
            exclusions(&params, &rows, 2027.0, 1.0)[0].radius,
            5.0
        );
        rows.radius = Some(vec![f64::NAN]);
        assert_eq!(
            exclusions(&params, &rows, 2027.0, 1.0)[0].radius,
            5.0
        );
    }

    #[test]
    fn proper_motion() {
        let gaia = params("gaia_dr3_source");
        let mut rows = rows(10.0, 60.0);
        rows.pmra = Some(vec![1000.0]);
        rows.pmdec = Some(vec![-2000.0]);
        rows.mag = Some(vec![20.0]);
        let exclusion = exclusions(&gaia, &rows, 2026.0, 1.0)[0];
        let ra = 10.0 + 10.0 / 3600.0 / 60.0_f64.to_radians().cos();
        let dec = 60.0 - 20.0 / 3600.0;
        assert!((exclusion.lon.to_degrees() - ra).abs() < 1e-12);
        assert!((exclusion.lat.to_degrees() - dec).abs() < 1e-12);

        // Null proper motions and reference epochs leave the position unchanged.
        let ls = params("legacy_survey_dr8");
        let mut rows = rows.clone();
        rows.pmra = Some(vec![f64::NAN]);
        rows.ref_epoch = Some(vec![f64::NAN]);
        let exclusion = exclusions(&ls, &rows, 2026.0, 1.0)[0];
        assert!((exclusion.lon.to_degrees() - 10.0).abs() < 1e-12);
    }

    #[test]
    fn invalid_positions_are_skipped() {
        let params = params("twomass_psc");
        let mut rows = rows(f64::NAN, 20.0);
        rows.mag = Some(vec![10.0]);
        assert!(exclusions(&params, &rows, 2027.0, 1.0).is_empty());
    }

    #[test]
    fn filter_and_extend() {
        let mut rows = Rows {
            ra: vec![1.0, 2.0, 3.0],
            dec: vec![4.0, 5.0, 6.0],
            mag: Some(vec![7.0, 8.0, 9.0]),
            ..Default::default()
        };
        let filtered = rows.filter(|i| i != 1);
        assert_eq!(filtered.ra, [1.0, 3.0]);
        assert_eq!(filtered.mag, Some(vec![7.0, 9.0]));
        rows.extend(filtered);
        assert_eq!(rows.len(), 5);
        assert_eq!(rows.mag.unwrap().len(), 5);
    }
}
