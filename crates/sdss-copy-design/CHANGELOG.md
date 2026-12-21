# Changelog

## 0.1.0 - 2026-12-20

### 🚀 New

- [#1](https://github.com/sdss/sdss-rs/pull/1): Initial version of `sdss-copy-design`, which copies an SDSS-V design from `sdss5db.targetdb` to `sdss6db.targetdb` under one or more new design_ids, matching its targets to the SDSS-VI catalogue through `catalogdb.sdss_id_flat`, optionally replacing skies and standards by position, and writing the assignments to a Parquet file that can be loaded again with `--input`.
- Added `--exposure` to set `exposure` and `field_exposure` of the new designs in `targetdb.design_to_field`. Without it, the new designs get consecutive exposures after the largest exposure of the field, instead of NULL.
- `targetdb.design.assignment_hash` of the new designs is now computed from their assignments, as mugatu does, instead of being left NULL.
- Added `--new-design-count`, an alternative to `--new-design-ids` that copies the design that number of times, with consecutive design_ids after the largest design_id in sdss6db.
