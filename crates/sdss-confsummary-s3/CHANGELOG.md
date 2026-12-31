# Changelog

## 0.1.2 - 2026-12-30

### 🔧 Fixed

- Resolve the name of the S3 host once every five minutes instead of for each request, which made all the commands very slow on hosts with a slow DNS server.

## 0.1.1 - 2026-12-30

### ✨ Improved

- `watch` now uploads several files at a time, 8 by default. Use the new `--jobs` option to change it.
- `sync` now starts downloading the objects while the bucket is still being listed, instead of waiting for the full listing.

## 0.1.0 - 2026-12-23

### 🚀 New

- [#2](https://github.com/sdss/sdss-rs/pull/2), [#3](https://github.com/sdss/sdss-rs/pull/3): Initial version, with three commands:
  - `watch` watches a directory for Parquet `confSummary` files and moves them to an S3 bucket, under `summary_files/<observatory>/<NNN>XXX/<NNNN>XX/`, deleting each file once the object in the bucket is confirmed to match it.
  - `sync` copies the contents of the bucket to a local directory, downloading only the objects that are new or whose size or modification time differ from the local copy.
  - `check` tests the connection to the bucket and that the credentials can write to it.
- Add a `--local-copy` option to `watch` to also keep a copy of each uploaded file in a local directory.
