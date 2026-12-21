//! Nearest-neighbour and radius matching of sky coordinates.
//!
//! - [`match_sky`]: the `k` nearest neighbours of each coordinate.
//! - [`match_sky_radius`]: all the neighbours of each coordinate within a radius.
//! - [`match_sky_radius_flat`]: same, but returns a flat list of [`SkyMatch`]. Uses less memory
//!   when most coordinates have no matches.
//! - [`SkyTree`]: a tree built once for several nearest-neighbour or radius searches.
//! - [`spherical_distance`]: the Haversine distance between two points.
//!
//! Coordinates are `(ra, dec)` tuples. All angles (coordinates, radii and distances) are in
//! radians. Lookups are parallelised with rayon.
//!
//! ```
//! use sdss_knn::match_sky_radius_flat;
//!
//! let to_rad = |ra: f64, dec: f64| (ra.to_radians(), dec.to_radians());
//!
//! let catalogue = [to_rad(10.0, 10.0), to_rad(20.0, -5.0)];
//! let targets = [to_rad(50.0, 50.0), to_rad(20.0, -5.0001)];
//!
//! let matches = match_sky_radius_flat(&catalogue, &targets, (1.0_f64 / 3600.0).to_radians())?;
//!
//! assert_eq!(matches.len(), 1);
//! assert_eq!((matches[0].index1, matches[0].index2), (1, 1));
//! # Ok::<(), anyhow::Error>(())
//! ```
//!
//! Matches are complete over the whole sky, including across RA=0/360 and at the poles.

mod knn;

pub use knn::{
    SkyMatch, SkyTree, match_sky, match_sky_radius, match_sky_radius_flat, spherical_distance,
};
