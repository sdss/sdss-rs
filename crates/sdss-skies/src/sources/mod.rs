//! Readers of the catalogue sources around a position: from a database or from HATS
//! collections.

pub mod database;
pub mod hats;
pub mod parquet;

use anyhow::Context;

use crate::catalogue::Rows;
use crate::config::{Catalogue, Location};

/// A cone on the sky, in degrees.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Cone {
    pub ra: f64,
    pub dec: f64,
    pub radius: f64,
}

/// Reads the rows of a catalogue around a position.
pub trait SourceReader: Sync {
    /// The rows of `catalogue` whose catalogue position is within `cone`.
    fn cone(&self, catalogue: &Catalogue, cone: Cone) -> anyhow::Result<Rows>;
}

/// Angular distance between two positions, in degrees.
pub fn distance_deg(ra1: f64, dec1: f64, ra2: f64, dec2: f64) -> f64 {
    cdshealpix::haversine_dist(
        ra1.to_radians(),
        dec1.to_radians(),
        ra2.to_radians(),
        dec2.to_radians(),
    )
    .to_degrees()
}

/// The readers of all the catalogues of a configuration, each used for the catalogues
/// in its location.
#[derive(Default)]
pub struct Readers {
    pub database: Option<database::DatabaseReader>,
    pub hats: Option<hats::HatsReader>,
    pub parquet: Option<parquet::ParquetReader>,
}

impl SourceReader for Readers {
    fn cone(&self, catalogue: &Catalogue, cone: Cone) -> anyhow::Result<Rows> {
        let reader: &dyn SourceReader = match &catalogue.location {
            Location::Database(_) => self.database.as_ref().map(|r| r as &dyn SourceReader),
            Location::Hats(_) => self.hats.as_ref().map(|r| r as &dyn SourceReader),
            Location::Parquet(_) => self.parquet.as_ref().map(|r| r as &dyn SourceReader),
        }
        .with_context(|| format!("no reader for {}", catalogue.name))?;
        reader.cone(catalogue, cone)
    }
}
