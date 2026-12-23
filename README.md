# sdss-rs

A collection of Rust-based tools for SDSS-VI, organised as a single Cargo workspace.

## Crates

| Crate | Type | Description |
| --- | --- | --- |
| [`sdss-confsummary-s3`](crates/sdss-confsummary-s3/) | binary | Move the Parquet confSummary files to an S3 bucket, and sync the bucket to a local directory. |
| [`sdss-copy-design`](crates/sdss-copy-design/) | binary | Copy SDSS-V designs from sdss5db to sdss6db, matching their targets to the SDSS-VI catalogue. |
| [`sdss-db`](crates/sdss-db/) | library | General PostgreSQL tools for the SDSS databases. |
| [`sdss-db-replication-dashboard`](crates/sdss-db-replication-dashboard/) | binary | Monitor the status of SDSS-VI database replication. |
| [`sdss-db-subset`](crates/sdss-db-subset/) | binary | Copy the subset of catalogue tables associated with a set of targets between databases. |
| [`sdss-knn`](crates/sdss-knn/) | library | Nearest-neighbour and radius matching of sky coordinates. |
| [`sdss-skies`](crates/sdss-skies/) | binary, library | Find and characterise valid sky positions: all-sky HEALPix masks of valid skies and sky catalogues. |
| [`sdss-tron-rmq-bridge`](crates/sdss-tron-rmq-bridge/) | binary, library | Bridge between the Tron hub and a RabbitMQ exchange with CLU actors. In development. |
| [`sdss-yanny-to-parquet`](crates/sdss-yanny-to-parquet/) | binary | Convert Yanny parameter files to Parquet. |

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

## Development

See [DEVELOPMENT.md](DEVELOPMENT.md) for the layout of the workspace, how to add new crates, and development and release instructions.

## License

BSD 3-Clause. See [LICENSE](LICENSE).
