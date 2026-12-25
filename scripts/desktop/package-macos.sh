#!/usr/bin/env bash
# Build a macOS Decepticon OSS Desktop .app and bundle the current
# work_server as a Tauri resource. Default bundle.targets stays ["nsis"]
# for Windows; this script passes --bundles app and does not change that.
set -euo pipefail

usage() {
    printf 'Usage: %s\n' "$0" >&2
    exit 2
}

[[ $# -eq 0 ]] || usage

if [[ $(uname -s) != Darwin ]]; then
    printf 'This package requires macOS.\n' >&2
    exit 1
fi

script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
repository=$(CDPATH= cd -- "$script_dir/../.." && pwd)
if [[ ! -f $repository/clients/desktop/src-tauri/tauri.conf.json ]]; then
    printf 'Run this script from a Decepticon worktree.\n' >&2
    exit 1
fi

compiler=$(rustc -vV)
if [[ $compiler != *apple-darwin* ]]; then
    printf 'This package requires a native macOS Rust toolchain.\n' >&2
    exit 1
fi

node=$(command -v node)
npm_cli=$(node -p "require('path').resolve(require('path').dirname(process.execPath), '..', 'lib', 'node_modules', 'npm', 'bin', 'npm-cli.js')")
if [[ ! -f $npm_cli ]]; then
    printf 'The Node.js installation must include npm-cli.js.\n' >&2
    exit 1
fi

scratch=$(mktemp -d "${TMPDIR:-/tmp}/decepticon-package.XXXXXX")
cleanup() {
    rm -rf "$scratch"
}
trap cleanup EXIT

cd "$repository"

"$repository/scripts/dev-rust.sh" +1.100 build --locked --release --bin work_server
target_dir=$("$repository/scripts/dev-rust.sh" --print-target-dir)
built_server=$target_dir/release/work_server
if [[ ! -f $built_server ]]; then
    printf 'Built work_server is missing: %s\n' "$built_server" >&2
    exit 1
fi

server_copy=$scratch/work_server
cp "$built_server" "$server_copy"
chmod +x "$server_copy"

overlay=$scratch/resources.json
python3 - "$server_copy" "$overlay" <<'PY'
import json
import sys

server_copy, overlay = sys.argv[1], sys.argv[2]
config = {
    "build": {"beforeBuildCommand": ""},
    "bundle": {"resources": {server_copy: "work_server"}},
}
with open(overlay, "w", encoding="utf-8") as handle:
    json.dump(config, handle)
    handle.write("\n")
PY

tauri_js=$repository/node_modules/@tauri-apps/cli/tauri.js
if [[ ! -f $tauri_js ]]; then
    "$node" "$npm_cli" ci --ignore-scripts --no-audit --no-fund
fi

cd "$repository/clients/desktop"
find "$repository/clients/desktop/src-tauri/src" -type f -name '*.rs' -exec touch {} +
"$node" "$repository/node_modules/typescript/bin/tsc" --noEmit
"$node" "$repository/node_modules/vite/bin/vite.js" build
"$node" "$tauri_js" build --bundles app --config "$overlay" -- --locked

app_bundle="$repository/clients/desktop/src-tauri/target/release/bundle/macos/Decepticon OSS Desktop.app"
bundled_server="$app_bundle/Contents/Resources/work_server"
if [[ ! -x $bundled_server ]]; then
    printf 'Bundled work_server is missing from %s\n' "$app_bundle" >&2
    exit 1
fi

printf '%s\n' "$app_bundle"
