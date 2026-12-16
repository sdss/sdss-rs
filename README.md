# sdss-rs

A collection of Rust-based tools for SDSS-VI, organised as a single Cargo workspace.

## Crates

| Crate                                                                    | Type    | Description                                          |
| ------------------------------------------------------------------------ | ------- | ---------------------------------------------------- |
| [`sdss-db-rs`](crates/sdss-db-rs/)                                       | library | General PostgreSQL tools for the SDSS databases.     |
| [`sdss-db-replication-dashboard`](crates/sdss-db-replication-dashboard/) | binary  | Monitor the status of SDSS-VI database replication.  |
| [`sdss-db-subset`](crates/sdss-db-subset/)                               | binary  | Copy the targetdb subset of catalogue tables to pipelines. |
| [`sdss-knn-rs`](crates/sdss-knn-rs/)                                     | library | Nearest-neighbour and radius matching of sky coordinates. |

Each crate has its own `README.md` with specific instructions.
The API documentation is published at <https://sdss.github.io/sdss-rs/> on every push to `main`.

## Layout

```
sdss-rs/
├── Cargo.toml          # Workspace manifest: shared metadata, dependencies, lints, profiles
├── Cargo.lock          # Single lockfile for the whole workspace
└── crates/
    └── <crate-name>/
        ├── Cargo.toml  # Crate manifest (inherits from the workspace)
        ├── README.md
        └── src/
```

## Building

```console
cargo build --workspace                   # build everything
cargo build -p sdss-db-replication-dashboard   # build a single crate
cargo build --profile optimised -p <crate>  # small, LTO-optimised binary
```

## Adding a new crate

1. Create it under `crates/`, e.g. `cargo new --bin crates/my-tool` (or `--lib`).
   It is picked up automatically by the `crates/*` glob in the workspace manifest.
2. In its `Cargo.toml`, inherit the shared metadata (`edition.workspace = true`,
   `license.workspace = true`, …) and add `[lints] workspace = true`.
3. Declare third-party dependencies in `[workspace.dependencies]` of the root
   `Cargo.toml` and reference them with `foo = { workspace = true }`.
4. If other crates should depend on it, add it to `[workspace.dependencies]` with a
   `path = "crates/my-tool"` entry.
5. Add a `README.md` and list the crate in the table above and in `docs/index.md`, the
   front page of the documentation site.

## Development

```console
cargo +nightly fmt --all          # rustfmt.toml uses nightly-only options
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace
cargo doc --workspace --no-deps --all-features --open
```

## License

BSD 3-Clause. See [LICENSE](LICENSE).
