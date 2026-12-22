# Changelog

## Next release

### 🚀 New

- [#6](https://github.com/sdss/sdss-rs/pull/6): `check` command, which checks if a sky position is a valid sky using a mask file, and a library with the same functionality for other crates (`SkyMask`).

## 0.1.0 - 2026-12-21

### 🚀 New

- [#4](https://github.com/sdss/sdss-rs/pull/4):
  - Initial version, with the `mask` command: computes an all-sky HEALPix mask of the pixels that are valid skies, following `is_valid_sky` in `target_selection`, and writes it to a Parquet file with a bitmap per chunk.
  - The catalogues and their parameters are defined in a YAML configuration file, and can be read from a database, from HATS collections, or from Parquet files.
  - `--generate-config` prints a configuration for a list of built-in catalogues with their default parameters.
- [#5](https://github.com/sdss/sdss-rs/pull/5):
  - `create-catalogue` command, which replaces `create_sky_catalogue` in `target_selection`: selects a sample of the valid skies of each catalogue in each HEALPix sampling pixel, weighted by the distance to the nearest source and optionally reusing the skies of a reference catalogue, and writes them, with the flags and nearest-neighbour distances of every catalogue, to a single Parquet file. The sampling is configured in the `sampling` section of the configuration, and catalogues can have an `alias` for the output columns.
  - `pixel_rule` configuration option for both commands: `overlap` (the default), as `get_sky_table`, excludes the pixel that contains each source and the pixels that overlap the disc of a bright source; `centre`, as `is_valid_sky`, excludes the pixels whose centre is within the fibre radius of a source or the disc of a bright source.
- `row_group_size` configuration option and `--row-group-size` flag: the number of chunks per row group of the output file, 8 for `mask` and 64 for `create-catalogue` by default. The row groups no longer depend on the number of workers.
