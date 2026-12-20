# Changelog

## Next release

### 🚀 New

- #1: Initial version of `sdss-copy-design`, which copies an SDSS-V design from `sdss5db.targetdb` to `sdss6db.targetdb` under one or more new design_ids, matching its targets to the SDSS-VI catalogue through `catalogdb.sdss_id_flat`, optionally replacing skies and standards by position, and writing the assignments to a Parquet file that can be loaded again with `--input`.
