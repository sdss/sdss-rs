# sdss-rs

A collection of Rust tools for [SDSS-VI](https://www.sdss.org), developed together as a single Cargo workspace. `sdss-rs` is not a crate itself: each crate below has its own version and can be used independently.

## Libraries

- [`sdss-db`](sdss_db/index.html): general PostgreSQL tools for the SDSS databases, including connections, row counts and logical replication queries. Used by the command-line tools below.
- [`sdss-knn`](sdss_knn/index.html): nearest-neighbour and radius matching of sky coordinates, complete over the whole sky and parallelised.

## Command-line tools

- [`sdss-confsummary-s3`](sdss_confsummary_s3/index.html): moves the Parquet `confSummary` files written by `jaeger` from a staging directory to an S3 bucket, organised by observatory and configuration ID as in `sdsscore`, as a systemd service; and syncs the contents of the bucket to a local directory, downloading only new and changed objects. See the [usage instructions](https://github.com/sdss/sdss-rs/tree/main/crates/sdss-confsummary-s3).
- [`sdss-copy-design`](sdss_copy_design/index.html): copies SDSS-V designs from `sdss5db.targetdb` to `sdss6db.targetdb`, matching their targets to the SDSS-VI catalogue with `sdss_id_flat` and replacing skies and standards by position. See the [usage instructions](https://github.com/sdss/sdss-rs/tree/main/crates/sdss-copy-design).
- [`sdss-db-replication-dashboard`](sdss_db_replication_dashboard/index.html): generates a static HTML page with the status of the logical replication between the SDSS-VI databases. See the [usage instructions](https://github.com/sdss/sdss-rs/tree/main/crates/sdss-db-replication-dashboard).
- [`sdss-db-subset`](sdss_db_subset/index.html): copies the rows of large catalogue tables that are associated with a set of targets from a source to a destination database, as defined in a YAML configuration file. See the [usage instructions](https://github.com/sdss/sdss-rs/tree/main/crates/sdss-db-subset).
- [`sdss-skies`](sdss_skies/index.html): finds and characterises valid sky positions. Its `mask` command computes an all-sky HEALPix mask of the pixels that are valid skies, and `create-catalogue` creates a sample of sky positions, as `create_sky_catalogue` in `target_selection`, from catalogues in a database, HATS collections or Parquet files, as defined in a YAML configuration file. Its `check` command, and the library it includes, check if a position is a valid sky using a mask. See the [usage instructions](https://github.com/sdss/sdss-rs/tree/main/crates/sdss-skies).
- [`sdss-tron-rmq-bridge`](sdss_tron_rmq_bridge/index.html): bridge between the Tron hub and a RabbitMQ exchange with CLU actors, in development. It makes the legacy actors available in the exchange, and the migrated ones in Tron, so that they can be migrated in any order. See the [usage instructions](https://github.com/sdss/sdss-rs/tree/main/crates/sdss-tron-rmq-bridge).
- [`sdss-yanny-to-parquet`](sdss_yanny_to_parquet/index.html): converts Yanny parameter files to Parquet, with the header keywords as columns with the same value in all the rows. See the [usage instructions](https://github.com/sdss/sdss-rs/tree/main/crates/sdss-yanny-to-parquet).

## Getting started

The command-line tools are installed directly from the [repository](https://github.com/sdss/sdss-rs), without cloning it:

```console
cargo install --git https://github.com/sdss/sdss-rs sdss-db-subset
```

The binary is installed in `~/.cargo/bin`; use `--root <dir>` to install it in `<dir>/bin` instead. See the [README](https://github.com/sdss/sdss-rs#installing-the-command-line-tools) for more options.

This documentation is built from the latest version of the `main` branch. The code is distributed under the BSD 3-Clause license.
