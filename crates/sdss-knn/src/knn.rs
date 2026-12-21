//! Sky matching with a k-d tree.
//!
//! The tree is built on 3D unit vectors, not on (RA, Dec), and uses the squared length of the
//! chord between two points as the metric. A k-d tree discards branches using the distance to
//! their bounding boxes, which is not valid for the Haversine distance on the (RA, Dec) plane
//! because it ignores the RA wrap and the convergence of the meridians at the poles. The chord
//! increases monotonically with the angular distance, so the neighbours are the same. The
//! distances returned are always Haversine distances.

use std::f64::consts::PI;

use anyhow::Result;
use cdshealpix::haversine_dist;
use kdtree::KdTree;
use kdtree::distance::squared_euclidean;
use rayon::prelude::*;

/// A k-d tree of unit vectors. The data is the index of the coordinate.
type Tree = KdTree<f64, usize, [f64; 3]>;

/// Padding added to the chord when searching within a radius, to account for rounding errors in
/// the unit vectors. The candidates are then filtered using the Haversine distance.
const CHORD_PADDING: f64 = 1e-14;

/// Converts a `(ra, dec)` coordinate, in radians, to a unit vector.
#[inline]
fn to_unit_vector(coord: &(f64, f64)) -> [f64; 3] {
    let (sin_ra, cos_ra) = coord.0.sin_cos();
    let (sin_dec, cos_dec) = coord.1.sin_cos();

    [cos_dec * cos_ra, cos_dec * sin_ra, sin_dec]
}

/// Builds a k-d tree from a set of coordinates.
fn build_tree(coords: &[(f64, f64)]) -> Result<Tree> {
    let mut kdtree = KdTree::new(3);

    for (i, coord) in coords.iter().enumerate() {
        kdtree.add(to_unit_vector(coord), i)?;
    }

    Ok(kdtree)
}

/// Finds the neighbours of `coord` within `radius`, in no particular order. `tree_coords` are the
/// coordinates used to build the tree. Returns tuples with the Haversine distance and the index.
fn find_within(
    kdtree: &Tree,
    tree_coords: &[(f64, f64)],
    coord: &(f64, f64),
    radius: f64,
) -> Result<impl Iterator<Item = (f64, usize)>> {
    let max_chord = 2.0 * (radius.clamp(0.0, PI) / 2.0).sin() + CHORD_PADDING;
    let candidates = kdtree.within(
        &to_unit_vector(coord),
        max_chord * max_chord,
        &squared_euclidean,
    )?;

    Ok(candidates
        .into_iter()
        .map(|(_, index)| {
            (
                coord_distance(coord, &tree_coords[*index]),
                *index,
            )
        })
        .filter(move |(distance, _)| *distance <= radius))
}

/// Same as [`spherical_distance`] for `(ra, dec)` tuples.
#[inline]
fn coord_distance(a: &(f64, f64), b: &(f64, f64)) -> f64 {
    spherical_distance(&[a.0, a.1], &[b.0, b.1])
}

/// Sorts neighbours by distance and, for ties, by index.
fn sort_neighbours(neighbours: &mut [(f64, usize)]) {
    neighbours.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
}

/// Calculates the spherical distance between two points, given as `[ra, dec]`. Units are in radians.
///
/// # Panics
/// If `a` or `b` have fewer than two elements.
#[inline]
pub fn spherical_distance(a: &[f64], b: &[f64]) -> f64 {
    debug_assert_eq!(a.len(), b.len());

    let (ra1, dec1) = (a[0], a[1]);
    let (ra2, dec2) = (b[0], b[1]);

    haversine_dist(ra1, dec1, ra2, dec2)
}

/// A k-d tree of sky coordinates, built once and queried many times.
///
/// The `match_sky*` functions build a tree for each call. Use this instead to run several
/// searches against the same coordinates, for example from different threads (the tree is
/// [`Sync`]). Coordinates and distances are in radians, and indices refer to the coordinates
/// the tree was built with.
pub struct SkyTree {
    tree: Tree,
    coords: Vec<(f64, f64)>,
}

impl SkyTree {
    /// Builds the tree.
    ///
    /// # Errors
    /// If any of the coordinates is not finite.
    pub fn new(coords: &[(f64, f64)]) -> Result<Self> {
        Ok(Self {
            tree: build_tree(coords)?,
            coords: coords.to_vec(),
        })
    }

    /// Number of coordinates in the tree.
    pub fn len(&self) -> usize {
        self.coords.len()
    }

    /// Whether the tree has no coordinates.
    pub fn is_empty(&self) -> bool {
        self.coords.is_empty()
    }

    /// The `k` nearest neighbours of `coord`, as tuples of the distance and the index, sorted by
    /// increasing distance and, for ties, by index. There are fewer than `k` if the tree has
    /// fewer than `k` coordinates.
    ///
    /// # Errors
    /// If `coord` is not finite.
    pub fn nearest(&self, coord: &(f64, f64), k: usize) -> Result<Vec<(f64, usize)>> {
        let mut neighbours = self
            .tree
            .nearest(&to_unit_vector(coord), k, &squared_euclidean)?
            .into_iter()
            .map(|(_, index)| {
                (
                    coord_distance(coord, &self.coords[*index]),
                    *index,
                )
            })
            .collect::<Vec<_>>();
        sort_neighbours(&mut neighbours);
        Ok(neighbours)
    }

    /// The neighbours of `coord` within `radius`, as tuples of the distance and the index,
    /// sorted by increasing distance and, for ties, by index.
    ///
    /// # Errors
    /// If `coord` is not finite.
    pub fn within(&self, coord: &(f64, f64), radius: f64) -> Result<Vec<(f64, usize)>> {
        let mut neighbours =
            find_within(&self.tree, &self.coords, coord, radius)?.collect::<Vec<_>>();
        sort_neighbours(&mut neighbours);
        Ok(neighbours)
    }
}

/// Matches two sets of spherical coordinates using a k-nearest neighbors search with Haversine distance.
///
/// This function is a simple wrapper around the [kdtree-rs](https://github.com/mrhooray/kdtree-rs)
/// crate. Distances are Haversine distances. Tree lookups are parallelised using rayon.
///
/// # Arguments
/// - `coords1`: A vector of tuples containing the right ascension and declination
///   of the first set of coordinates. Units are in radians.
/// - `coords2`: A vector of tuples containing the right ascension and declination
///   of the second set of coordinates. Units are in radians.
/// - `k`: The number of nearest neighbors to search for.
///
/// # Returns
/// A vector with the same length as `coords2`, in which the i-th element is a vector of tuples for
/// all the neighbours of `coords2[i]` in `coords1` up to the k-th neighbour. Each tuple contains
/// the distance to the neighbour and the index of the neighbour in `coords1`, sorted by increasing
/// distance and, for ties, by index. There are fewer than `k` neighbours if `coords1` has fewer than `k` elements.
///
/// # Errors
/// If any of the coordinates is not finite.
pub fn match_sky(
    coords1: &[(f64, f64)],
    coords2: &[(f64, f64)],
    k: usize,
) -> Result<Vec<Vec<(f64, usize)>>> {
    // Build the tree using the first set of coordinates.
    let kdtree = build_tree(coords1)?;

    // For each coordinate in the second set, find the k nearest neighbors in the first set.
    // We use rayon to parallelise the lookups.
    let matches = coords2
        .par_iter()
        .map(|coord| {
            let mut neighbours = kdtree
                .nearest(&to_unit_vector(coord), k, &squared_euclidean)?
                .into_iter()
                .map(|(_, index)| (coord_distance(coord, &coords1[*index]), *index))
                .collect::<Vec<_>>();
            sort_neighbours(&mut neighbours);

            Ok(neighbours)
        })
        .collect::<Result<_>>()?;

    Ok(matches)
}

/// Matches two sets of spherical coordinates using a radius search with Haversine distance.
///
/// This function is a simple wrapper around the [kdtree-rs](https://github.com/mrhooray/kdtree-rs)
/// crate. Distances are Haversine distances. Tree lookups are parallelised using rayon.
///
/// # Arguments
/// - `coords1`: A vector of tuples containing the right ascension and declination
///   of the first set of coordinates. Units are in radians.
/// - `coords2`: A vector of tuples containing the right ascension and declination
///   of the second set of coordinates. Units are in radians.
/// - `radius`: The radius within which to search for neighbors. Units are in radians.
///
/// # Returns
/// A vector with the same length as `coords2`, in which the i-th element is a vector of tuples for
/// all the neighbours of `coords2[i]` in `coords1` within the specified radius. Each tuple contains
/// the distance to the neighbour and the index of the neighbour in `coords1`, sorted by increasing
/// distance and, for ties, by index.
///
/// # Errors
/// If any of the coordinates is not finite.
pub fn match_sky_radius(
    coords1: &[(f64, f64)],
    coords2: &[(f64, f64)],
    radius: f64,
) -> Result<Vec<Vec<(f64, usize)>>> {
    // Build the tree using the first set of coordinates.
    let kdtree = build_tree(coords1)?;

    // For each coordinate in the second set, find the neighbors within the radius in the first set.
    let matches = coords2
        .par_iter()
        .map(|coord| {
            let mut neighbours = find_within(&kdtree, coords1, coord, radius)?.collect::<Vec<_>>();
            sort_neighbours(&mut neighbours);

            Ok(neighbours)
        })
        .collect::<Result<_>>()?;

    Ok(matches)
}

/// A single match returned by [`match_sky_radius_flat`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SkyMatch {
    /// Index of the coordinate in the second set (the query).
    pub index2: usize,
    /// Index of the neighbour in the first set.
    pub index1: usize,
    /// Distance between the two coordinates, in radians.
    pub distance: f64,
}

/// Same as [`match_sky_radius`] but returns a flat vector of matches.
///
/// [`match_sky_radius`] allocates one vector per coordinate in `coords2`, even if it has no
/// matches. This function only stores the matches. They are ordered by `index2` and, for each
/// `index2`, by increasing distance, as returned by [`match_sky_radius`]. Ties in distance are
/// broken by `index1`.
///
/// The k-d tree is built on the smaller of the two sets of coordinates, which reduces the memory
/// used by the tree. The distance is symmetric so the matches do not depend on which set is
/// used to build the tree.
///
/// # Errors
/// If any of the coordinates is not finite.
pub fn match_sky_radius_flat(
    coords1: &[(f64, f64)],
    coords2: &[(f64, f64)],
    radius: f64,
) -> Result<Vec<SkyMatch>> {
    let mut matches = if coords1.len() <= coords2.len() {
        radius_search(
            coords1,
            coords2,
            radius,
            |tree_index, query_index, distance| SkyMatch {
                index2: query_index,
                index1: tree_index,
                distance,
            },
        )?
    } else {
        radius_search(
            coords2,
            coords1,
            radius,
            |tree_index, query_index, distance| SkyMatch {
                index2: tree_index,
                index1: query_index,
                distance,
            },
        )?
    };

    // Sort by index2, then by distance and index1. The order of the matches returned by the
    // tree is not guaranteed.
    matches.par_sort_unstable_by(|a, b| {
        a.index2
            .cmp(&b.index2)
            .then(a.distance.total_cmp(&b.distance))
            .then(a.index1.cmp(&b.index1))
    });

    Ok(matches)
}

/// Builds a k-d tree with `tree_coords` and finds all the neighbours of each coordinate in
/// `query_coords` within `radius`. `to_match` receives the index in `tree_coords`, the index in
/// `query_coords` and the distance, and returns the match.
fn radius_search<F>(
    tree_coords: &[(f64, f64)],
    query_coords: &[(f64, f64)],
    radius: f64,
    to_match: F,
) -> Result<Vec<SkyMatch>>
where
    F: Fn(usize, usize, f64) -> SkyMatch + Sync,
{
    let kdtree = build_tree(tree_coords)?;

    let matches = query_coords
        .par_iter()
        .enumerate()
        .map(|(query_index, coord)| {
            Ok(find_within(&kdtree, tree_coords, coord, radius)?
                .map(|(distance, tree_index)| to_match(tree_index, query_index, distance))
                .collect::<Vec<_>>())
        })
        .try_fold(
            Vec::new,
            |mut acc, matches: Result<Vec<SkyMatch>>| {
                acc.extend(matches?);
                Ok::<_, anyhow::Error>(acc)
            },
        )
        .try_reduce(Vec::new, |mut a, mut b| {
            a.append(&mut b);
            Ok(a)
        })?;

    Ok(matches)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_match_sky_radius_flat_matches_nested() {
        let to_rad = |ra: f64, dec: f64| (ra.to_radians(), dec.to_radians());

        let coords1 = vec![
            to_rad(10.0, 10.0),
            to_rad(10.0, 10.0001),
            to_rad(20.0, -5.0),
            to_rad(10.001, 10.0),
        ];
        let coords2 = vec![
            to_rad(10.00001, 10.0),
            to_rad(50.0, 50.0),
            to_rad(20.0, -5.00001),
        ];
        let radius = (1.0f64 / 3600.0).to_radians();

        let nested = match_sky_radius(&coords1, &coords2, radius).unwrap();
        let flat = match_sky_radius_flat(&coords1, &coords2, radius).unwrap();

        let expected = nested
            .iter()
            .enumerate()
            .flat_map(|(index2, matches)| {
                matches.iter().map(move |(distance, index1)| SkyMatch {
                    index2,
                    index1: *index1,
                    distance: *distance,
                })
            })
            .collect::<Vec<_>>();

        assert_eq!(flat, expected);

        // Target 0 matches 0 and 1 (closest first), target 1 has no matches, target 2 matches 2.
        let pairs = flat
            .iter()
            .map(|m| (m.index2, m.index1))
            .collect::<Vec<_>>();
        assert_eq!(pairs, vec![(0, 0), (0, 1), (2, 2)]);
    }

    /// Returns pseudo-random coordinates in radians in a small patch around the RA=0 line.
    fn random_coords(n: usize, seed: u64) -> Vec<(f64, f64)> {
        // Simple linear congruential generator to avoid adding a dependency.
        let mut state = seed;
        let mut next = move || {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (state >> 11) as f64 / (1u64 << 53) as f64
        };

        (0..n)
            .map(|_| {
                // RA in [359.99, 360.01) wrapped to [0, 360), Dec in [-0.01, 0.01).
                let ra = (359.99 + next() * 0.02) % 360.0;
                let dec = -0.01 + next() * 0.02;
                (ra.to_radians(), dec.to_radians())
            })
            .collect()
    }

    #[test]
    fn test_sky_tree_matches_functions() {
        let coords1 = random_coords(400, 3);
        let coords2 = random_coords(50, 4);
        let radius = (5.0f64 / 3600.0).to_radians();
        let tree = SkyTree::new(&coords1).unwrap();
        assert_eq!(tree.len(), 400);

        let nearest = match_sky(&coords1, &coords2, 3).unwrap();
        let within = match_sky_radius(&coords1, &coords2, radius).unwrap();
        for (i, coord) in coords2.iter().enumerate() {
            assert_eq!(tree.nearest(coord, 3).unwrap(), nearest[i]);
            assert_eq!(tree.within(coord, radius).unwrap(), within[i]);
        }

        let empty = SkyTree::new(&[]).unwrap();
        assert!(empty.is_empty());
        assert!(empty.nearest(&coords2[0], 1).unwrap().is_empty());
        assert!(SkyTree::new(&[(f64::NAN, 0.0)]).is_err());
    }

    #[test]
    fn test_match_sky_radius_flat_tree_side() {
        // The radius is large enough that each target has several neighbours.
        let radius = (5.0f64 / 3600.0).to_radians();

        let small = random_coords(500, 1);
        let large = random_coords(3000, 2);

        let expected = |coords1: &Vec<(f64, f64)>, coords2: &Vec<(f64, f64)>| {
            let mut expected = match_sky_radius(coords1, coords2, radius)
                .unwrap()
                .iter()
                .enumerate()
                .flat_map(|(index2, matches)| {
                    matches.iter().map(move |(distance, index1)| SkyMatch {
                        index2,
                        index1: *index1,
                        distance: *distance,
                    })
                })
                .collect::<Vec<_>>();
            expected.sort_by(|a, b| {
                a.index2
                    .cmp(&b.index2)
                    .then(a.distance.total_cmp(&b.distance))
                    .then(a.index1.cmp(&b.index1))
            });
            expected
        };

        // Tree built on coords1 (smaller) and on coords2 (smaller).
        for (coords1, coords2) in [(&small, &large), (&large, &small)] {
            let flat = match_sky_radius_flat(coords1, coords2, radius).unwrap();
            let expected = expected(coords1, coords2);

            assert!(flat.len() > coords1.len().min(coords2.len()));
            assert_eq!(flat, expected);
        }
    }
}
