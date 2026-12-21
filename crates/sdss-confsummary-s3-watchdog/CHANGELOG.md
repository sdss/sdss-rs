# Changelog

## Next release

### 🚀 New

- #2: Initial version: watches a directory for Parquet `confSummary` files and moves them to an S3 bucket, under `summary_files/<observatory>/<NNN>XXX/<NNNN>XX/`, deleting each file once the object in the bucket is confirmed to match it. `--check` tests the connection to the bucket and that the credentials can write to it.
