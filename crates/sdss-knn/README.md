# sdss-knn

Nearest-neighbour and radius matching of sky coordinates, using a k-d tree ([`kdtree`](https://docs.rs/kdtree)). Lookups are parallelised with [`rayon`](https://docs.rs/rayon). The code was originally part of [`xmatch-rs`](https://github.com/sdss/xmatch-rs), but here the tree is built on 3D unit vectors instead of (RA, Dec), so that no neighbours are missed across RA=0/360 or near the poles. The distances returned are Haversine distances.

| Item | What it does |
| --- | --- |
| `match_sky` | Finds the `k` nearest neighbours in `coords1` of each coordinate in `coords2`. |
| `match_sky_radius` | Finds all the neighbours in `coords1` of each coordinate in `coords2` within a radius. |
| `match_sky_radius_flat` | Same as `match_sky_radius`, but returns a flat `Vec<SkyMatch>`. Uses less memory when most coordinates have no matches. |
| `SkyTree` | A tree of coordinates built once, for several `nearest` (k nearest neighbours) or `within` (radius) searches, for example from different threads. |
| `spherical_distance` | Haversine distance between two points. |

Coordinates are `(ra, dec)` tuples. All angles, including radii and distances, are in **radians**. Non-finite coordinates return an error.

## Usage

```toml
[dependencies]
sdss-knn = { git = "https://github.com/sdss/sdss-rs" }
```

```rust
use sdss_knn::match_sky_radius_flat;

let radius = (1.0_f64 / 3600.0).to_radians();
for m in match_sky_radius_flat(&catalogue, &targets, radius)? {
    println!("target {} matches {} at {} rad", m.index2, m.index1, m.distance);
}
```
