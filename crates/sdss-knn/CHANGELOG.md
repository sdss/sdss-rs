# Changelog

## Next release

### 🚀 New

- [#5](https://github.com/sdss/sdss-rs/pull/5): `SkyTree`: a tree of coordinates built once for several nearest-neighbour or radius searches.
- Initial version, based on `knn.rs` from `xmatch-rs`, with the same function signatures.
- `match_sky`: the `k` nearest neighbours of each coordinate.
- `match_sky_radius` and `match_sky_radius_flat`: all the neighbours of each coordinate within a radius, the latter as a flat list that uses less memory when most coordinates have no matches.
- `spherical_distance`: Haversine distance between two points.
- The k-d tree is built on 3D unit vectors instead of (RA, Dec), so that no neighbours are missed across RA=0/360 or near the poles. Lookups are parallelised with `rayon`, results are sorted by distance, and non-finite coordinates return an error instead of panicking.
