//! Fibres of the original designs and their new assignments.

use std::fmt;

use crate::db::CartonToTarget;

/// The kind of target a fibre is assigned to, from its sdss5db carton.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Category {
    Science,
    Standard,
    Sky,
}

impl Category {
    pub fn from_carton(carton: &str) -> Self {
        if carton.starts_with("ops_sky") {
            Self::Sky
        } else if carton.starts_with("ops_std") {
            Self::Standard
        } else {
            Self::Science
        }
    }

    /// The category with this name (see [`Category::as_str`]).
    pub fn parse(name: &str) -> Option<Self> {
        [Self::Science, Self::Standard, Self::Sky]
            .into_iter()
            .find(|category| category.as_str() == name)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Science => "science",
            Self::Standard => "standard",
            Self::Sky => "sky",
        }
    }
}

impl fmt::Display for Category {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// How a fibre was assigned in the new design.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Status {
    /// The catalogid was matched using `sdss_id_flat`.
    Matched,
    /// The target was replaced by a nearby one, by position.
    Replaced,
    /// The fibre is not assigned.
    Unassigned,
}

impl Status {
    /// The status with this name (see [`Status::as_str`]).
    pub fn parse(name: &str) -> Option<Self> {
        [Self::Matched, Self::Replaced, Self::Unassigned]
            .into_iter()
            .find(|status| status.as_str() == name)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Matched => "matched",
            Self::Replaced => "replaced",
            Self::Unassigned => "unassigned",
        }
    }
}

/// A fibre assignment of a design in sdss5db.
#[derive(Debug, Clone, PartialEq)]
pub struct Fibre {
    pub assignment_pk: i64,
    pub design_id: i64,
    pub holeid: String,
    pub observatory: String,
    pub instrument: String,
    pub catalogid: i64,
    pub ra: Option<f64>,
    pub dec: Option<f64>,
    pub carton: String,
    pub category: Category,
}

/// The new assignment of a fibre in sdss6db.
#[derive(Debug, Clone, PartialEq)]
pub struct NewAssignment {
    /// [`Status::Matched`] or [`Status::Replaced`].
    pub status: Status,
    pub c2t: CartonToTarget,
    /// For replaced fibres, the distance between the original and the new target, in
    /// arcsec, from their `targetdb.target` coordinates.
    pub replacement_distance: Option<f64>,
    pub hole_pk: i64,
}

/// A fibre of the original design and, if it has one, its new assignment.
#[derive(Debug, Clone, PartialEq)]
pub struct Outcome {
    pub fibre: Fibre,
    pub new: Option<NewAssignment>,
    /// `catalogdb.catalog` coordinates of the new catalogid.
    pub new_ra: Option<f64>,
    pub new_dec: Option<f64>,
    /// Distance, in arcsec, between the original position and (`new_ra`, `new_dec`).
    pub new_distance: Option<f64>,
}

impl Outcome {
    pub fn status(&self) -> Status {
        self.new
            .as_ref()
            .map_or(Status::Unassigned, |new| new.status)
    }
}

/// Angular distance, in arcsec, between two positions in degrees (haversine formula).
pub fn angular_distance(ra1: f64, dec1: f64, ra2: f64, dec2: f64) -> f64 {
    let (ra1, dec1, ra2, dec2) = (
        ra1.to_radians(),
        dec1.to_radians(),
        ra2.to_radians(),
        dec2.to_radians(),
    );
    let hav = ((dec2 - dec1) / 2.0).sin().powi(2)
        + dec1.cos() * dec2.cos() * ((ra2 - ra1) / 2.0).sin().powi(2);
    (2.0 * hav.sqrt().min(1.0).asin()).to_degrees() * 3600.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn category() {
        assert_eq!(
            Category::from_carton("ops_sky_boss_best"),
            Category::Sky
        );
        assert_eq!(
            Category::from_carton("ops_std_apogee"),
            Category::Standard
        );
        assert_eq!(
            Category::from_carton("mwm_yso_disk_apogee"),
            Category::Science
        );
        assert!(Category::Science < Category::Standard && Category::Standard < Category::Sky);
    }

    #[test]
    fn distance() {
        assert_eq!(angular_distance(10.0, 20.0, 10.0, 20.0), 0.0);
        assert!((angular_distance(10.0, 0.0, 10.0, 1.0 / 3600.0) - 1.0).abs() < 1e-6);
        // RA offsets shrink with cos(dec).
        let d = angular_distance(0.0, 60.0, 2.0 / 3600.0, 60.0);
        assert!((d - 1.0).abs() < 1e-4, "{d}");
        // Across RA = 0.
        let d = angular_distance(359.9999, 0.0, 0.0001, 0.0);
        assert!((d - 0.72).abs() < 1e-6, "{d}");
        assert!((angular_distance(0.0, 90.0, 0.0, -90.0) - 180.0 * 3600.0).abs() < 1e-6);
    }
}
