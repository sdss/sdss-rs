# sdss-rs

A collection of Rust tools for [SDSS-VI](https://www.sdss.org), developed together as a single
Cargo workspace. `sdss-rs` is not a crate itself: each crate below has its own version and can be
used independently.

## Libraries

- [`sdss-db-rs`](sdss_db/index.html) (imported as `sdss_db`): general PostgreSQL tools for the SDSS
  databases, including connections, row counts and logical replication queries. Used by the
  command-line tools below.
- [`sdss-knn-rs`](sdss_knn/index.html): nearest-neighbour and radius matching of sky coordinates,
  complete over the whole sky and parallelised.

## Command-line tools

- [`sdss-db-replication-dashboard`](sdss_db_replication_dashboard/index.html): generates a static
  HTML page with the status of the logical replication between the SDSS-VI databases.
  See the [usage instructions](https://github.com/sdss/sdss-rs/tree/main/crates/sdss-db-replication-dashboard).
- [`sdss-db-subset`](sdss_db_subset/index.html): copies the rows of large catalogue tables that are
  associated with targets in `targetdb` from the operations database to pipelines.
  See the [usage instructions](https://github.com/sdss/sdss-rs/tree/main/crates/sdss-db-subset).

## Getting started

The tools are installed from a checkout of the [repository](https://github.com/sdss/sdss-rs):

```console
git clone https://github.com/sdss/sdss-rs
cd sdss-rs
cargo install --path crates/sdss-db-subset
```

This documentation is built from the latest version of the `main` branch. The code is distributed
under the BSD 3-Clause license.
