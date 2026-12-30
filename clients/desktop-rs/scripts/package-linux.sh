#!/usr/bin/env bash
set -euo pipefail

if [[ $(uname -s) != Linux ]]; then
    printf 'This package script requires Linux.\n' >&2
    exit 1
fi

script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
workspace=$(CDPATH= cd -- "$script_dir/.." && pwd)
repository=$(CDPATH= cd -- "$workspace/../.." && pwd)
out_dir=${1:-$workspace/dist}
desktop_target=${CARGO_TARGET_DIR:-$workspace/target}

CARGO_TARGET_DIR="$desktop_target" "$repository/scripts/dev-rust.sh" +1.100 build \
    --locked --release --bin work_server
CARGO_TARGET_DIR="$desktop_target" cargo build --locked --release \
    --manifest-path "$workspace/Cargo.toml" -p decepticon-ui

server="$desktop_target/release/work_server"
desktop="$desktop_target/release/decepticon-ui"
[[ -x $server ]] || { printf 'Built work_server is missing: %s\n' "$server" >&2; exit 1; }
[[ -x $desktop ]] || { printf 'Built decepticon-ui is missing: %s\n' "$desktop" >&2; exit 1; }

architecture=$(uname -m)
package_name="decepticon-desktop-linux-$architecture"
scratch=$(mktemp -d "${TMPDIR:-/tmp}/decepticon-desktop-rs.XXXXXX")
trap 'rm -rf "$scratch"' EXIT
mkdir -p "$scratch/$package_name/resources" "$out_dir"
cp "$desktop" "$scratch/$package_name/decepticon-ui"
cp "$server" "$scratch/$package_name/resources/work_server"
cp "$repository/LICENSE" "$scratch/$package_name/LICENSE"
cp "$workspace/README.md" "$scratch/$package_name/README.md"
chmod +x "$scratch/$package_name/decepticon-ui" "$scratch/$package_name/resources/work_server"

archive="$out_dir/$package_name.tar.gz"
tar -czf "$archive" -C "$scratch" "$package_name"
printf '%s\n' "$archive"
