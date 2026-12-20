# sdss-rs

A collection of Rust-based tools for SDSS-VI, organised as a single Cargo workspace.

## Crates

| Crate | Type | Description |
| --- | --- | --- |
| [`sdss-copy-design`](crates/sdss-copy-design/) | binary | Copy SDSS-V designs from sdss5db to sdss6db, matching their targets to the SDSS-VI catalogue. |
| [`sdss-db`](crates/sdss-db/) | library | General PostgreSQL tools for the SDSS databases. |
| [`sdss-db-replication-dashboard`](crates/sdss-db-replication-dashboard/) | binary | Monitor the status of SDSS-VI database replication. |
| [`sdss-db-subset`](crates/sdss-db-subset/) | binary | Copy the subset of catalogue tables associated with a set of targets between databases. |
| [`sdss-knn`](crates/sdss-knn/) | library | Nearest-neighbour and radius matching of sky coordinates. |

Each crate has its own `README.md` with specific instructions. The API documentation is published at <https://sdss.github.io/sdss-rs/> on every push to `main`.

## Installing the command-line tools

### With the install script

The [`install.sh`](install.sh) script installs a command-line tool with a single command, without cloning the repository. Give it the name of the crate to install (in this example, `sdss-db-subset`):

```console
curl -LsSf https://raw.githubusercontent.com/sdss/sdss-rs/main/install.sh | bash -s -- sdss-db-subset
```

By default, it installs the latest release of the crate, or the `main` branch if the crate has no releases yet. Pre-releases (e.g. `0.2.0-alpha.1`) are skipped and must be requested explicitly with `--tag`. If the [GitHub release](https://github.com/sdss/sdss-rs/releases) of the tag has a prebuilt binary that runs on the system (Linux with glibc 2.35 or newer, or macOS, on x86_64 or arm64), the script downloads it, verifies its SHA256 checksum, and copies it to `~/.local/bin`. Otherwise, it builds the crate from source with `cargo install` (see below), which requires a [Rust toolchain](https://rustup.rs).

Options are passed after the crate name:

- `--tag <tag>` installs a specific tag, including pre-releases, given either in full (`sdss-db-subset-0.2.0`) or as a version (`0.2.0`).
- `--branch <branch>` builds a branch from source. Prebuilt binaries are only available for tags.
- `--source` always builds from source, even if a prebuilt binary is available. `--binary` does the opposite: it fails instead of building from source if there is no prebuilt binary for the system.
- `--root <dir>` installs the binary in `<dir>/bin` instead of `~/.local/bin`. Make sure that `<dir>/bin` is in your `PATH`.
- `--profile <name>` and `--force` are passed to `cargo install` when building from source (see below).
- `--dry-run` prints what would be done without installing anything.

For example, to build the `main` branch from source with the `optimised` profile and install it in `/opt/sdss/bin`:

```console
curl -LsSf https://raw.githubusercontent.com/sdss/sdss-rs/main/install.sh | bash -s -- sdss-db-subset --branch main --profile optimised --root /opt/sdss
```

Run the script with `--help` for the full list of options. The script queries GitHub to find the latest release; if the anonymous API rate limit is hit, set the `GITHUB_TOKEN` environment variable or pass `--tag` or `--branch`.

### With cargo

The binaries can be installed directly from GitHub with `cargo install`, without cloning the repository. Because the repository is a workspace with several crates, the name of the crate to install must be given (in this example, `sdss-db-subset`):

```console
cargo install --git https://github.com/sdss/sdss-rs sdss-db-subset
```

Some useful options:

- `--root <dir>` installs the binary in `<dir>/bin` instead of the default `~/.cargo/bin` (or `$CARGO_HOME/bin`). For example, `--root ~/.local` installs it in `~/.local/bin`, and `--root /usr/local` installs it system-wide. The default can also be changed with the `CARGO_INSTALL_ROOT` environment variable. Make sure that `<dir>/bin` is in your `PATH`.
- `--tag <tag>`, `--branch <branch>` or `--rev <sha>` install a specific version instead of the latest commit on `main`.
- `--profile <name>` selects the profile used to build the binary. The default is `release` (thin LTO, stripped). `--profile optimised` uses full LTO and a single codegen unit and optimises for size (`opt-level = "s"`, `panic = "abort"`). It produces the most optimised and smallest binary, but is noticeably slower to compile. The profiles are defined in the workspace `Cargo.toml`.
- `--locked` uses the versions of the dependencies in the workspace's `Cargo.lock`.
- `--force` reinstalls the binary even if the same version is already installed, for example to update to the latest commit on `main`.

For example, to install a specific tag, built with the `optimised` profile, in `/opt/sdss/bin`:

```console
cargo install --locked --git https://github.com/sdss/sdss-rs --tag <tag> --profile optimised --root /opt/sdss sdss-db-subset
```

To uninstall a binary, run `cargo uninstall <crate>` (with the same `--root`, if one was used).

Prebuilt binaries for Linux and macOS (x86_64 and arm64) are also attached to the [GitHub release](https://github.com/sdss/sdss-rs/releases) of each tagged version of a command-line tool, together with their SHA256 checksums.

## Releasing

Each crate is tagged independently as `<crate-name>-<version>`, where `<version>` must match the version in the crate's `Cargo.toml` and have a `## <version> - <date>` section in its `CHANGELOG.md`. Pushing the tag runs the [release workflow](.github/workflows/release.yml), which creates a GitHub release named `<crate-name> <version>` with the notes from the changelog and, for binary crates, builds and uploads the binaries. All the crate tags that point to the same commit are released together, and crates that already have a release are skipped. Versions with a pre-release suffix (e.g. `0.2.0-alpha.1`) are marked as pre-releases.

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

## Adding a new crate

1. Create it under `crates/`, e.g. `cargo new --bin crates/my-tool` (or `--lib`). It is picked up automatically by the `crates/*` glob in the workspace manifest.
2. In its `Cargo.toml`, inherit the shared metadata (`edition.workspace = true`, `license.workspace = true`, …) and add `[lints] workspace = true`.
3. Declare third-party dependencies in `[workspace.dependencies]` of the root `Cargo.toml` and reference them with `foo = { workspace = true }`.
4. If other crates should depend on it, add it to `[workspace.dependencies]` with a `path = "crates/my-tool"` entry.
5. Add a `README.md` and list the crate in the table above and in `docs/index.md`, the front page of the documentation site.

## Development

```console
cargo +nightly fmt --all          # rustfmt.toml uses nightly-only options
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace
cargo doc --workspace --no-deps --all-features --open
```

## License

BSD 3-Clause. See [LICENSE](LICENSE).
