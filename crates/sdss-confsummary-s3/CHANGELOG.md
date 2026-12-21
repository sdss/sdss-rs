# Changelog

## Next release

### 🚀 New

- #2: Initial version: watches a directory for Parquet `confSummary` files and moves them to an S3 bucket, under `summary_files/<observatory>/<NNN>XXX/<NNNN>XX/`, deleting each file once the object in the bucket is confirmed to match it. `--check` tests the connection to the bucket and that the credentials can write to it.
- #3: `sync` copies the contents of the bucket to a local directory, downloading only the objects that are new or whose size or modification time differ from the local copy.

### 💥 Breaking changes

- #3: Renamed the crate and binary from `sdss-confsummary-s3-watchdog` to `sdss-confsummary-s3`, with the `watch`, `sync` and `check` subcommands (`--check` is now `check`). The environment variables are now prefixed with `SDSS_CONFSUMMARY_S3_`, and the directories of `watch` and `sync` use `SDSS_CONFSUMMARY_S3_WATCH_DIRECTORY` and `SDSS_CONFSUMMARY_S3_SYNC_DIRECTORY`.
