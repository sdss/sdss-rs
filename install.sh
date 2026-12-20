#!/usr/bin/env bash
#
# Install a command-line tool from the sdss-rs workspace.
#
#   curl -LsSf https://raw.githubusercontent.com/sdss/sdss-rs/main/install.sh | bash -s -- <crate> [options]
#
# By default the latest release of the crate (tag `<crate>-<version>`, excluding
# pre-releases) is installed, or `main` if the crate has no releases yet. If the GitHub release of the tag
# has a prebuilt binary that runs on this system, it is downloaded and
# installed; otherwise the crate is built from source with `cargo install`.
# Run with `--help` for the list of options.

set -euo pipefail

REPO="${SDSS_RS_REPO:-sdss/sdss-rs}"

# The Linux binaries are built on ubuntu-22.04 (see .github/workflows/release.yml)
# and require at least its version of glibc.
MIN_GLIBC="2.35"

usage() {
    cat <<EOF
Install a command-line tool from the sdss-rs workspace.

Usage:
    install.sh <crate> [options]

Arguments:
    <crate>              Name of the binary crate to install (e.g. sdss-db-subset).

Options:
    --tag <tag>          Install a tag. Either the full tag (<crate>-<version>) or
                         only the version (e.g. 0.2.0).
    --branch <branch>    Build a branch from source.
    --source             Always build from source, even if a prebuilt binary exists.
    --binary             Only install a prebuilt binary; fail if there is none for
                         this system.
    --root <dir>         Install the binary in <dir>/bin (default: ~/.local).
    --profile <name>     Cargo profile used to build from source (default: release).
    --force              Reinstall from source even if the same version is installed.
    --repo <owner/name>  GitHub repository (default: sdss/sdss-rs).
    --dry-run            Print what would be done without installing anything.
    -h, --help           Show this help and exit.

Without --tag or --branch, the latest release of the crate is installed, or the
main branch if the crate has no releases. Pre-releases (e.g. 0.2.0-alpha.1) are
only installed when requested with --tag. Prebuilt binaries only exist for tags.

Environment variables:
    GITHUB_TOKEN         Token used for GitHub API requests (optional).
    SDSS_RS_REPO         Same as --repo.
EOF
}

if [[ -t 2 ]]; then
    green=$'\033[1;32m' yellow=$'\033[1;33m' red=$'\033[1;31m' reset=$'\033[0m'
else
    green="" yellow="" red="" reset=""
fi

info() { printf '%sinfo%s: %s\n' "$green" "$reset" "$*" >&2; }
warn() { printf '%swarning%s: %s\n' "$yellow" "$reset" "$*" >&2; }
err() {
    printf '%serror%s: %s\n' "$red" "$reset" "$*" >&2
    exit 1
}

has() { command -v "$1" >/dev/null 2>&1; }

# Print the command, then run it unless this is a dry run.
run() {
    printf '+ %s\n' "$*" >&2
    if [[ -z "$dry_run" ]]; then
        "$@"
    fi
}

crate=""
tag=""
branch=""
mode="auto"
root="${HOME}/.local"
profile=""
force=""
dry_run=""

while [[ $# -gt 0 ]]; do
    case "$1" in
        --tag)
            tag="${2:?--tag requires a value}"
            shift 2
            ;;
        --branch)
            branch="${2:?--branch requires a value}"
            shift 2
            ;;
        --source) mode="source" && shift ;;
        --binary) mode="binary" && shift ;;
        --root)
            root="${2:?--root requires a value}"
            shift 2
            ;;
        --profile)
            profile="${2:?--profile requires a value}"
            shift 2
            ;;
        --force) force=1 && shift ;;
        --repo)
            REPO="${2:?--repo requires a value}"
            shift 2
            ;;
        --dry-run) dry_run=1 && shift ;;
        -h | --help)
            usage
            exit 0
            ;;
        -*) err "unknown option: $1 (see --help)" ;;
        *)
            [[ -z "$crate" ]] || err "unexpected argument: $1 (see --help)"
            crate="$1"
            shift
            ;;
    esac
done

[[ -n "$crate" ]] || err "the name of the crate to install is required (see --help)"
[[ -z "$tag" || -z "$branch" ]] || err "--tag and --branch cannot be used together"
[[ "$mode" != "binary" || -z "$branch" ]] || err "prebuilt binaries are only available for tags, not for --branch"
has curl || err "curl is required"

# A bare version is turned into the crate's tag.
if [[ "$tag" =~ ^v?[0-9] ]]; then
    tag="${crate}-${tag#v}"
fi

curl_get() {
    local auth=()
    if [[ -n "${GITHUB_TOKEN:-}" && "$1" == https://api.github.com/* ]]; then
        auth=(-H "Authorization: Bearer ${GITHUB_TOKEN}")
    fi
    curl --proto '=https' --tlsv1.2 -fsSL ${auth[@]+"${auth[@]}"} "$@"
}

# Print the tags of the crate, one per line.
list_tags() {
    if has git; then
        git ls-remote --tags --refs "https://github.com/${REPO}" "refs/tags/${crate}-*" 2>/dev/null |
            sed -n 's|.*refs/tags/||p' && return 0
    fi
    curl_get "https://api.github.com/repos/${REPO}/git/matching-refs/tags/${crate}-" |
        sed -n 's|.*"ref": *"refs/tags/\([^"]*\)".*|\1|p'
}

# Print the latest full release tag of the crate (by version), or nothing.
# Pre-releases (e.g. 0.2.0-alpha.1) are ignored; install them with --tag.
latest_tag() {
    local tags
    tags=$(list_tags) || err "could not list the tags of ${REPO}; use --tag or --branch"
    printf '%s\n' "$tags" | awk -v prefix="${crate}-" '
        index($0, prefix) == 1 {
            version = substr($0, length(prefix) + 1)
            if (version !~ /^[0-9]+\.[0-9]+\.[0-9]+$/) next
            split(version, v, ".")
            printf "%09d.%09d.%09d %s\n", v[1], v[2], v[3], $0
        }' | LC_ALL=C sort | tail -n 1 | cut -d ' ' -f 2
}

# Print the target triple of the prebuilt binary for this system, or nothing.
detect_target() {
    local os arch glibc
    os=$(uname -s)
    arch=$(uname -m)
    case "$arch" in
        x86_64 | amd64) arch="x86_64" ;;
        aarch64 | arm64) arch="aarch64" ;;
        *) return 0 ;;
    esac
    case "$os" in
        Darwin) echo "${arch}-apple-darwin" ;;
        Linux)
            glibc=$(getconf GNU_LIBC_VERSION 2>/dev/null | awk '{print $2}') || true
            if [[ -z "$glibc" ]]; then
                info "glibc not found (the prebuilt Linux binaries require glibc >= ${MIN_GLIBC})"
            elif [[ "$(printf '%s\n%s\n' "$MIN_GLIBC" "$glibc" | sort -t . -k 1,1n -k 2,2n | head -n 1)" != "$MIN_GLIBC" ]]; then
                info "glibc ${glibc} is older than the ${MIN_GLIBC} required by the prebuilt Linux binaries"
            else
                echo "${arch}-unknown-linux-gnu"
            fi
            ;;
    esac
}

sha256() {
    if has sha256sum; then
        sha256sum "$1" | awk '{print $1}'
    elif has shasum; then
        shasum -a 256 "$1" | awk '{print $1}'
    else
        return 1
    fi
}

# Install the prebuilt binary of $tag. Returns non-zero if it is not available
# or does not run on this system.
install_binary() {
    local target archive url tmp expected actual bin
    target=$(detect_target)
    if [[ -z "$target" ]]; then
        info "no prebuilt binary for this system ($(uname -s) $(uname -m))"
        return 1
    fi

    archive="${tag}-${target}"
    url="https://github.com/${REPO}/releases/download/${tag}"
    info "downloading ${url}/${archive}.tar.gz"
    if [[ -n "$dry_run" ]]; then
        printf '+ install the binaries in %s into %s\n' "${archive}.tar.gz" "${root}/bin" >&2
        return 0
    fi

    tmp=$(mktemp -d)
    # shellcheck disable=SC2064
    trap "rm -rf '${tmp}'" EXIT
    if ! curl_get -o "${tmp}/${archive}.tar.gz" "${url}/${archive}.tar.gz"; then
        info "no prebuilt binary for ${target} in the ${tag} release"
        return 1
    fi

    if curl_get -o "${tmp}/${archive}.sha256" "${url}/${archive}.sha256"; then
        expected=$(awk '{print $1}' "${tmp}/${archive}.sha256")
        if actual=$(sha256 "${tmp}/${archive}.tar.gz"); then
            [[ "$expected" == "$actual" ]] || err "checksum mismatch for ${archive}.tar.gz"
        else
            warn "sha256sum or shasum not found, skipping the checksum verification"
        fi
    else
        warn "no checksum found for ${archive}.tar.gz, skipping the checksum verification"
    fi

    mkdir "${tmp}/bin"
    tar -xzf "${tmp}/${archive}.tar.gz" -C "${tmp}/bin" || err "could not extract ${archive}.tar.gz"

    # Check that the binaries run on this system (e.g. that the shared libraries
    # they link to are present) before installing them.
    local bins=()
    for bin in "${tmp}"/bin/*; do
        [[ -f "$bin" && -x "$bin" ]] && bins+=("$bin")
    done
    [[ ${#bins[@]} -gt 0 ]] || err "no binaries found in ${archive}.tar.gz"
    for bin in "${bins[@]}"; do
        if ! "$bin" --help >/dev/null 2>&1; then
            info "the prebuilt $(basename "$bin") does not run on this system"
            return 1
        fi
    done

    mkdir -p "${root}/bin" || err "could not create ${root}/bin"
    for bin in "${bins[@]}"; do
        cp -f "$bin" "${root}/bin/" || err "could not copy $(basename "$bin") to ${root}/bin"
        info "installed ${root}/bin/$(basename "$bin")"
    done

    # `cargo install` prints the same warning when building from source.
    case ":${PATH}:" in
        *":${root}/bin:"*) ;;
        *) warn "${root}/bin is not in your PATH; add it to run ${crate}" ;;
    esac
}

install_source() {
    if ! has cargo; then
        [[ -z "$dry_run" ]] || warn "cargo not found"
        [[ -n "$dry_run" ]] || err "cargo is required to build ${crate} from source; install Rust from https://rustup.rs and try again"
    fi

    local args=(install --locked --git "https://github.com/${REPO}" --root "$root")
    if [[ -n "$tag" ]]; then
        args+=(--tag "$tag")
    else
        args+=(--branch "$branch")
    fi
    [[ -z "$profile" ]] || args+=(--profile "$profile")
    [[ -z "$force" ]] || args+=(--force)
    args+=("$crate")

    info "building ${crate} (${tag:-branch ${branch}}) from source"
    run cargo "${args[@]}"
}

if [[ -z "$tag" && -z "$branch" ]]; then
    tag=$(latest_tag)
    if [[ -n "$tag" ]]; then
        info "latest release of ${crate} is ${tag}"
    else
        if [[ "$mode" == "binary" ]]; then
            err "${crate} has no releases, so there are no prebuilt binaries"
        fi
        branch="main"
        info "${crate} has no releases, installing from the main branch"
    fi
fi

if [[ -n "$tag" && "$mode" != "source" ]]; then
    if ! install_binary; then
        if [[ "$mode" == "binary" ]]; then
            err "no usable prebuilt binary of ${tag} for this system"
        fi
        info "falling back to building from source"
        install_source
    fi
else
    install_source
fi
