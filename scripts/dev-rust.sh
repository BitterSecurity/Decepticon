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
if [[ -z ${CARGO_TARGET_DIR:-} ]]; then
    # Each worktree needs its own target directory. Sharing one lets Cargo
    # run a stale test binary built from another worktree's divergent
    # sources (#1327). The main worktree keeps the legacy unsuffixed name so
    # an existing verified cache stays valid; linked worktrees get a stable
    # suffix from their canonical path. Downloaded crates stay shared in
    # CARGO_HOME, outside the target directory.
    if [[ $(realpath "$repo_root") == $(realpath "$git_common_dir/..") ]]; then
        export CARGO_TARGET_DIR=$git_common_dir/decepticon-cargo-target
    else
        worktree_name=$(basename -- "$repo_root")
        worktree_hash=$(printf '%s' "$(realpath "$repo_root")" | sha256sum | cut -c1-12)
        export CARGO_TARGET_DIR=$git_common_dir/decepticon-cargo-target-$worktree_name-$worktree_hash
    fi
fi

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
cd "$repo_root/runtime/quantum-agent"

slot=${DECEPTICON_BUILD_SLOT:-}
if [[ -z $slot && -x ${HOME:-}/.local/bin/with-build-slot ]]; then
    slot=${HOME}/.local/bin/with-build-slot
fi
if [[ -n $slot ]]; then
    if [[ ! -f $slot ]]; then
        printf 'Build-slot script does not exist: %s\n' "$slot" >&2
        exit 2
    fi
    if $focused; then
        exec bash "$slot" --focused cargo "$@"
    fi
    exec bash "$slot" cargo "$@"
fi

exec cargo "$@"
