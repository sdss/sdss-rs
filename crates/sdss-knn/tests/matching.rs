//! Tests of the public API, including comparisons with a brute-force search.

use std::f64::consts::{FRAC_PI_2, PI};

use sdss_knn::{match_sky, match_sky_radius, match_sky_radius_flat, spherical_distance};

type Coords = Vec<(f64, f64)>;

fn to_rad(ra: f64, dec: f64) -> (f64, f64) {
    (ra.to_radians(), dec.to_radians())
}

/// Returns `n` pseudo-random coordinates with RA and Dec in the given ranges, in degrees.
/// RA is wrapped to [0, 360).
fn random_patch(n: usize, seed: u64, ra: (f64, f64), dec: (f64, f64)) -> Coords {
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
            let ra = ra.0 + next() * (ra.1 - ra.0);
            to_rad(
                ra.rem_euclid(360.0),
                dec.0 + next() * (dec.1 - dec.0),
            )
        })
        .collect()
}

/// For each coordinate in `coords2`, returns all of `coords1` sorted by distance.
fn brute_force(coords1: &Coords, coords2: &Coords) -> Vec<Vec<(f64, usize)>> {
    coords2
        .iter()
        .map(|b| {
            let mut all = coords1
                .iter()
                .enumerate()
                .map(|(i, a)| (spherical_distance(&[b.0, b.1], &[a.0, a.1]), i))
                .collect::<Vec<_>>();
            all.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
            all
        })
        .collect()
}

/// Checks the three matching functions against a brute-force search.
fn assert_matches_brute_force(ra: (f64, f64), dec: (f64, f64)) {
    let coords1 = random_patch(1500, 1, ra, dec);
    let coords2 = random_patch(1000, 2, ra, dec);
    let radius = 0.05_f64.to_radians();
    let k = 3;

    let all = brute_force(&coords1, &coords2);

    let nearest = all.iter().map(|m| m[..k].to_vec()).collect::<Vec<_>>();
    assert_eq!(match_sky(&coords1, &coords2, k).unwrap(), nearest);

    let within = all
        .iter()
        .map(|m| {
            m.iter()
                .copied()
                .filter(|(distance, _)| *distance <= radius)
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    assert!(within.iter().any(|m| m.len() > 1));
    assert_eq!(
        match_sky_radius(&coords1, &coords2, radius).unwrap(),
        within
    );

    let flat = match_sky_radius_flat(&coords1, &coords2, radius)
        .unwrap()
        .iter()
        .map(|m| (m.index2, m.index1))
        .collect::<Vec<_>>();
    let expected = within
        .iter()
        .enumerate()
        .flat_map(|(index2, m)| m.iter().map(move |(_, index1)| (index2, *index1)))
        .collect::<Vec<_>>();
    assert_eq!(flat, expected);
}

#[test]
fn spherical_distance_known_values() {
    let check = |a: [f64; 2], b: [f64; 2], expected: f64| {
        assert!((spherical_distance(&a, &b) - expected).abs() < 1e-12);
        assert!((spherical_distance(&b, &a) - expected).abs() < 1e-12);
    };

    check([1.0, 0.5], [1.0, 0.5], 0.0);
    check([0.0, 0.0], [FRAC_PI_2, 0.0], FRAC_PI_2);
    check([0.0, -FRAC_PI_2], [0.0, FRAC_PI_2], PI);
    // All RAs are the same point at the pole.
    check([0.0, FRAC_PI_2], [2.0, FRAC_PI_2], 0.0);
    // Across RA=0.
    check([0.01, 0.0], [2.0 * PI - 0.01, 0.0], 0.02);
}

#[test]
fn match_sky_sorts_by_distance_and_limits_k() {
    let coords1 = [to_rad(10.0, 0.3), to_rad(10.0, 0.1), to_rad(10.0, 0.2)];
    let coords2 = [to_rad(10.0, 0.0)];

    let indices = |k: usize| {
        match_sky(&coords1, &coords2, k).unwrap()[0]
            .iter()
            .map(|(_, index)| *index)
            .collect::<Vec<_>>()
    };

    assert_eq!(indices(0), Vec::<usize>::new());
    assert_eq!(indices(2), vec![1, 2]);
    assert_eq!(indices(10), vec![1, 2, 0]);
}

#[test]
fn equator_matches_brute_force() {
    assert_matches_brute_force((100.0, 101.0), (-0.5, 0.5));
}

#[test]
fn high_declination_matches_brute_force() {
    assert_matches_brute_force((100.0, 105.0), (79.0, 80.0));
}

#[test]
fn ra_wrap_matches_brute_force() {
    assert_matches_brute_force((359.5, 360.5), (-0.5, 0.5));
}

#[test]
fn poles_match_brute_force() {
    assert_matches_brute_force((0.0, 360.0), (89.0, 90.0));
    assert_matches_brute_force((0.0, 360.0), (-90.0, -89.0));
}

#[test]
fn equivalent_ra_values_match() {
    // RA in [-180, 180) and [0, 360) can be mixed.
    let coords1 = [to_rad(-0.5, 0.0)];
    let coords2 = [to_rad(359.5, 0.0)];

    let matches = match_sky_radius_flat(&coords1, &coords2, 1e-9).unwrap();
    assert_eq!(matches.len(), 1);
}

#[test]
fn extreme_radii() {
    let coords1 = random_patch(200, 1, (0.0, 360.0), (-90.0, 90.0));
    let coords2 = random_patch(100, 2, (0.0, 360.0), (-90.0, 90.0));
    let count = |coords2: &Coords, radius: f64| {
        match_sky_radius_flat(&coords1, coords2, radius)
            .unwrap()
            .len()
    };

    // A radius of 180 degrees or more includes the whole sky.
    assert_eq!(count(&coords2, PI), 200 * 100);
    assert_eq!(count(&coords2, 10.0), 200 * 100);
    assert_eq!(count(&coords2, f64::INFINITY), 200 * 100);

    // A radius of zero only includes identical coordinates.
    assert_eq!(count(&coords1, 0.0), 200);
    assert_eq!(count(&coords1, -1.0), 0);
    assert_eq!(count(&coords1, f64::NAN), 0);
}

#[test]
fn duplicate_coordinates_are_ordered_by_index() {
    // More duplicates than the capacity of a leaf in the tree.
    let coords1 = vec![to_rad(10.0, 10.0); 50];
    let coords2 = [to_rad(10.0, 10.0)];

    let nested = match_sky_radius(&coords1, &coords2, 1e-6).unwrap();
    let indices = nested[0].iter().map(|(_, i)| *i);
    assert!(indices.eq(0..50));

    let flat = match_sky_radius_flat(&coords1, &coords2, 1e-6).unwrap();
    assert!(flat.iter().map(|m| m.index1).eq(0..50));
}

#[test]
fn empty_inputs() {
    let empty: &[(f64, f64)] = &[];
    let coords = [to_rad(10.0, 10.0)];

    assert_eq!(
        match_sky(empty, &coords, 1).unwrap(),
        vec![vec![]]
    );
    assert_eq!(
        match_sky_radius(empty, &coords, 1.0).unwrap(),
        vec![vec![]]
    );
    assert!(
        match_sky_radius_flat(empty, &coords, 1.0)
            .unwrap()
            .is_empty()
    );

    assert!(match_sky(&coords, empty, 1).unwrap().is_empty());
    assert!(match_sky_radius(&coords, empty, 1.0).unwrap().is_empty());
    assert!(
        match_sky_radius_flat(&coords, empty, 1.0)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn non_finite_coordinates_return_an_error() {
    let good = [to_rad(10.0, 10.0)];

    for bad in [[(f64::NAN, 0.0)], [(0.0, f64::INFINITY)]] {
        for (coords1, coords2) in [(&good, &bad), (&bad, &good)] {
            assert!(match_sky(coords1, coords2, 1).is_err());
            assert!(match_sky_radius(coords1, coords2, 1.0).is_err());
            assert!(match_sky_radius_flat(coords1, coords2, 1.0).is_err());
        }
    }
}
