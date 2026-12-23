# Changelog

## Next release

### 🚀 New

- [#7](https://github.com/sdss/sdss-rs/pull/7): Initial version. Converts Yanny parameter files to Parquet, with the header keywords as columns before the columns of the structure. Values that indicate missing data can be replaced with nulls with `--null`.
- Add a `--jobs` option to convert several files at the same time.
