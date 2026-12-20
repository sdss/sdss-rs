# Development

Notes for developing the crates in the sdss-rs workspace. See the [README](README.md) for an overview of the crates and how to install the command-line tools, and [AGENTS.md](AGENTS.md) for the working rules followed in this repository.

## Layout

```text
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

## Formatting, linting and testing

```console
cargo +nightly fmt --all          # rustfmt.toml uses nightly-only options
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace
cargo doc --workspace --no-deps --all-features --open
```

## Adding a new crate

1. Create it under `crates/`, e.g. `cargo new --bin crates/my-tool` (or `--lib`). It is picked up automatically by the `crates/*` glob in the workspace manifest.
2. In its `Cargo.toml`, inherit the shared metadata (`edition.workspace = true`, `license.workspace = true`, …) and add `[lints] workspace = true`.
3. Declare third-party dependencies in `[workspace.dependencies]` of the root `Cargo.toml` and reference them with `foo = { workspace = true }`.
4. If other crates should depend on it, add it to `[workspace.dependencies]` with a `path = "crates/my-tool"` entry.
5. Add a `README.md` and list the crate in the table in the [README](README.md) and in `docs/index.md`, the front page of the documentation site.

## Releasing

Each crate is tagged independently as `<crate-name>-<version>`, where `<version>` must match the version in the crate's `Cargo.toml` and have a `## <version> - <date>` section in its `CHANGELOG.md`. Pushing the tag runs the [release workflow](.github/workflows/release.yml), which creates a GitHub release named `<crate-name> <version>` with the notes from the changelog and, for binary crates, builds and uploads the binaries. All the crate tags that point to the same commit are released together, and crates that already have a release are skipped. Versions with a pre-release suffix (e.g. `0.2.0-alpha.1`) are marked as pre-releases.
