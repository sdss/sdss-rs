# AGENTS.md

## Mission

This repository is a collection of Rust tools for SDSS-VI, organised as a single Cargo workspace. It contains library crates with shared functionality and binary crates that implement command line tools built on them. It is a Rust-only project.

`sdss-rs` is not a crate itself. Each crate in `crates/` has its own version, is released independently, and can be used on its own, either from other crates in the workspace or from other projects through a `git` dependency.

Keep changes small, correct, and consistent with the existing architecture. Prefer the least invasive fix that preserves the public API of the libraries and the behaviour of the command line tools.

## Project structure

- `Cargo.toml` — Workspace manifest: shared metadata, third-party dependency versions (`[workspace.dependencies]`), internal crates, lints, and build profiles (`release`, `optimised`).
- `Cargo.lock` — Single lockfile for the whole workspace.
- `crates/<crate-name>/` — One directory per crate, picked up automatically by the `crates/*` glob in the workspace manifest. Each crate has its own `Cargo.toml` (inheriting the workspace metadata and lints), `README.md`, and `src/`.
- `DEVELOPMENT.md` — Developer documentation: workspace layout, building, testing, adding a new crate, and releasing.
- `docs/index.md` — Front page of the API documentation site, published on every push to `main`.
- `.github/workflows/` — CI: lint (`rustfmt`, `clippy`), tests, and documentation.

There are two kinds of crates: library crates, which provide shared functionality and can also be used by other projects, and binary crates, which implement the command line tools and depend on the libraries. Internal crates that other crates depend on are listed in `[workspace.dependencies]` with a `path` entry. Unit tests live next to the code in `#[cfg(test)]` modules; integration tests live in each crate's `tests/` directory.

## Working rules

- Preserve backwards compatibility of the public API of the library crates, the configuration files of the command line tools, and their command line options and environment variables, unless a task explicitly requires a breaking change.
- Keep the CLI behaviour stable unless the issue requires otherwise.
- Avoid unrelated refactors or broad cleanup in the same patch, and do not touch crates unrelated to the task.
- Add or update tests for any bug fix or feature change that affects runtime behaviour.
- Match the surrounding style and naming conventions of the file being edited.
- Use `log` for messages from the libraries; the binaries set up the logger (`simplelog`).
- Declare third-party dependencies in `[workspace.dependencies]` of the root `Cargo.toml` and reference them with `foo = { workspace = true }`. New crates go under `crates/`, inherit the workspace metadata and lints, and must be listed in the root `README.md` and in `docs/index.md` (see "Adding a new crate" in `DEVELOPMENT.md`).
- Functionality shared by several crates belongs in a library crate, not duplicated in the binaries.
- When a change affects the usage of a crate, update its `README.md`.
- Do not commit or push anything without explicit permission.
- Unless explicitly asked, commit the changes directly to main, but do not commit and push in one action, since the user may change their mind and want to open a PR with the just committed changes.
- Try to follow the 72/80 rule for commit messages. It's OK to go a bit over 72 (but ideally no more than 80 characters) if necessary for clarity.
- If the change affects a crate rather than the entire repo, start the commit or PR title with the crate name, e.g., `sdss-db: update dependencies`.
- Keep PR titles reasonably short (ideally no more than 60 characters but more if needed for clarity).
- Unless directed otherwise, merge PRs with a squash merge, and make the squash commit follow the same format GitHub uses by default: `<PR title> (#<PR-number>)` as the subject, and the messages of the commits in the PR as the body, each starting with `*` and separated by a blank line (for example, `gh pr merge <PR-number> --squash`, which uses this format). After merging, unless directed otherwise, switch to `main`, pull the merge commit, and delete the PR branch both locally and in the remote.

### Maintaining the CHANGELOG.md files

- Each crate has its own `CHANGELOG.md` in its directory (`crates/<crate-name>/CHANGELOG.md`). Only update the changelogs of the crates affected by a change. Create the file if it does not exist yet.
- The CHANGELOG file is a Markdown file in which the second level header is the release version, in the format `## <version> - <release-date>`. Possible subsections are:
  - `### 🚀 New` for new features.
  - `### ✨ Improved` for improvements on existing features.
  - `### 🔧 Fixed` for bug fixes.
  - `### 💥 Breaking changes` for breaking changes.
  - `### ⚙️ Engineering` for behind-the-scenes changes that do not affect the user (packaging, linting, build system, etc.)
- Changes to the currently untagged version go under `## Next release`.
- When opening a PR for a change, the change must be preceded by a link to the PR in the format `- [#<PR-number>](https://github.com/sdss/sdss-rs/pull/<PR-number>): <text describing the change>`. Use full links, not bare `#<PR-number>` references, so that they also work outside GitHub (for example, in the published documentation or a local copy). If a change comes from several PRs, link all of them, separated by commas.
- If a PR has multiple changes in the same subsection, list the PR once, as `- [#<PR-number>](https://github.com/sdss/sdss-rs/pull/<PR-number>):`, followed by a nested list with one sub-item per change, instead of repeating the PR for each change.
- When a change streams from a PR, only include a short paragraph with the main changes, do not include a very long description summarizing the PR.
- Keep items with PR numbers on top and ordered by PR.
- Always keep the Markdown files properly formatted and linted.

### Markdown

- Lint and format markdown files using common rules like [these](https://github.com/markdownlint/markdownlint/blob/main/docs/RULES.md).
- Do not hard-wrap lines: write each paragraph and list item on a single line. For this reason, the line length rule (MD013) is disabled.
- Write tables in the compact style: separate cells with a pipe surrounded by spaces, do not pad cells to align the columns, and use `| --- |` for the separator row, not dashes as long as the column.
- If `markdownlint` is not installed, run it with `npx` (requires Node.js) if present, which downloads it on the fly without installing it:

  ```console
  npx -y markdownlint-cli --ignore target --disable MD013 -- '**/*.md'
  ```

  Add `--fix` to fix the issues that can be fixed automatically, and check the remaining ones by hand. To lint only some files, pass them instead of `'**/*.md'`.

  Otherwise, use [these rules](https://github.com/markdownlint/markdownlint/blob/main/docs/RULES.md) to the best of your ability.

### Tagging

- Crates are tagged independently, with tags in the format `<crate-name>-<version>` (for example `my-tool-0.2.0`). The version should NOT be prefixed by a `v`.
- When asked to tag, always confirm with the user if you do not receive the crate and a version or a semantic part to update (for example `Tag a new minor version of my-tool`). Update the crate's `CHANGELOG.md` by converting the `Next release` section to the released format.
- If a tagged crate depends on an internal crate with unreleased changes, point this out to the user before tagging.
- After tagging and pushing, bump the crate's version to the next alpha release (e.g., from `0.2.3` bump to `0.2.4-alpha.1`), also in `[workspace.dependencies]` if the crate is listed there. Do not add the `Next release` header in the `CHANGELOG` until the first change.

## Validation commands

Run the smallest relevant validation for the scope of the change (use `-p <crate>` to restrict a command to one crate). The commands used by CI are:

- `cargo test --workspace --all-targets --all-features`
- `cargo clippy --workspace --all-targets --all-features -- -D warnings`
- `cargo +nightly fmt --all -- --check` (`rustfmt.toml` uses nightly-only options)

If documentation comments or `docs/index.md` change, also check that `cargo doc --workspace --no-deps --all-features` builds without warnings.

## Before finishing

- Verify the relevant checks pass before claiming completion.
- Summarise the verification commands and outcomes in the final response.
- Keep commit messages and PR summaries focused on the behaviour that changed.

## Communication expectations

- Be explicit about assumptions when something is ambiguous.
- Call out risk or edge cases when a fix changes observable behaviour.
- If a task is blocked by missing context, ask for the required information instead of guessing.
