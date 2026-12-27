#!/usr/bin/env bash
set -euo pipefail

usage() {
    printf 'Usage: %s [--focused] cargo-arguments...\n       %s --print-target-dir\n' "$0" "$0" >&2
    exit 2
}

repo_root=$(git rev-parse --show-toplevel 2>/dev/null) || usage
if [[ ! -f "$repo_root/runtime/quantum-agent/Cargo.toml" ]]; then
    printf 'Run this script from a Decepticon worktree.\n' >&2
    exit 2
fi

git_common_dir=$(git rev-parse --path-format=absolute --git-common-dir)
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$git_common_dir/decepticon-cargo-target}

if [[ ${1:-} == --print-target-dir ]]; then
    [[ $# -eq 1 ]] || usage
    printf '%s\n' "$CARGO_TARGET_DIR"
    exit 0
fi

focused=false
if [[ ${1:-} == --focused ]]; then
    focused=true
    shift
fi
[[ $# -gt 0 ]] || usage
[[ ${1:-} != --print-target-dir ]] || usage

export CARGO_INCREMENTAL=${CARGO_INCREMENTAL:-0}
export CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS:-2}
export CARGO_PROFILE_DEV_DEBUG=${CARGO_PROFILE_DEV_DEBUG:-line-tables-only}
export CARGO_PROFILE_TEST_DEBUG=${CARGO_PROFILE_TEST_DEBUG:-line-tables-only}
subcommand=${1:-}
if [[ $subcommand == +* ]]; then subcommand=${2:-}; fi
cd "$repo_root/runtime/quantum-agent"
case "$subcommand" in
    fmt|metadata|fetch|tree|locate-project|verify-project|help|--list|--help|-h|--version|-V)
        exec cargo "$@"
        ;;
esac

# A shared Cargo target can treat another worktree's local crate as fresh when
# its source has an older timestamp. Refresh sources only inside the build lock.
cargo_exec=$repo_root/scripts/cargo
export DECEPTICON_RUST_SOURCE_ROOT=$repo_root/runtime/quantum-agent
if [[ -f $repo_root/runtime/python-checkpoint-migrate/Cargo.toml ]]; then
    export DECEPTICON_RUST_EXTRA_SOURCE_ROOT=$repo_root/runtime/python-checkpoint-migrate
fi

slot=${DECEPTICON_BUILD_SLOT:-}
if [[ -n $slot ]]; then
    if [[ ! -f $slot ]]; then
        printf 'Build wrapper does not exist: %s\n' "$slot" >&2
        exit 2
    fi
    if $focused; then
        exec bash "$slot" --focused "$cargo_exec" "$@"
    fi
    exec bash "$slot" "$cargo_exec" "$@"
fi

if command -v flock >/dev/null 2>&1; then
    exec flock -x "$git_common_dir/decepticon-cargo-run.lock" "$cargo_exec" "$@"
fi
if command -v lockf >/dev/null 2>&1; then
    exec lockf -k "$git_common_dir/decepticon-cargo-run.lock" "$cargo_exec" "$@"
fi

printf 'A shared Cargo target needs DECEPTICON_BUILD_SLOT, flock, or lockf.\n' >&2
exit 2
