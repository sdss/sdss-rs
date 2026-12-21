# Changelog

## Next release

### 🚀 New

- [#4](https://github.com/sdss/sdss-rs/pull/4):
  - Initial version, with the `mask` command: computes an all-sky HEALPix mask of the pixels that are valid skies, following `is_valid_sky` in `target_selection`, and writes it to a Parquet file with a bitmap per chunk.
  - The catalogues and their parameters are defined in a YAML configuration file, and can be read from a database, from HATS collections, or from Parquet files.
  - `--generate-config` prints a configuration for a list of built-in catalogues with their default parameters.
