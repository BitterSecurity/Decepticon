#!/usr/bin/env bash
# Build a local macOS .app for the desktop Works preview.
#
# Mirrors package-windows.ps1: build work_server, map that exact binary into the
# bundle's Resources with a temporary Tauri config overlay, and ask Tauri for a
# single .app bundle. The app is ad-hoc signed only; it is not notarized.
set -euo pipefail

usage() {
    printf 'Usage: %s [--preview]\n' "$0" >&2
    printf '  --preview  build debug work_server and a debug Tauri host\n' >&2
    exit 2
}

preview=false
case $# in
    0) ;;
    1) [[ $1 == --preview ]] || usage; preview=true ;;
    *) usage ;;
esac

if [[ $(uname -s) != Darwin ]]; then
    printf 'This package must be built on macOS.\n' >&2
    exit 2
fi
host=$(rustc -vV | sed -n 's/^host: //p')
case $host in
    aarch64-apple-darwin|x86_64-apple-darwin) ;;
    *) printf 'This package requires a native macOS Rust toolchain (host was %s).\n' "${host:-unknown}" >&2; exit 2 ;;
esac
command -v node >/dev/null || { printf 'Node.js is required.\n' >&2; exit 2; }

script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
repository=$(git -C "$script_dir" rev-parse --show-toplevel)
desktop=$repository/clients/desktop
manifest=$desktop/src-tauri/Cargo.toml
profile=release
$preview && profile=debug

scratch=$(mktemp -d "${TMPDIR:-/tmp}/decepticon-package.XXXXXX")
cp "$manifest" "$scratch/Cargo.toml.orig"
cleanup() {
    # The Tauri CLI rewrites dependency feature lists in Cargo.toml; keep the source tree unchanged.
    cmp -s "$scratch/Cargo.toml.orig" "$manifest" || cp "$scratch/Cargo.toml.orig" "$manifest"
    rm -rf "$scratch"
}
trap cleanup EXIT

# Build work_server through the shared development target and build lock.
# dev-rust.sh finds the repository from the current directory, so run it from this checkout.
cd "$repository"
cargo_arguments=(build --locked --bin work_server)
$preview || cargo_arguments+=(--release)
"$repository/scripts/dev-rust.sh" "${cargo_arguments[@]}"
target_dir=$("$repository/scripts/dev-rust.sh" --print-target-dir)
built_server=$target_dir/$profile/work_server
[[ -x $built_server ]] || { printf 'Built work_server is missing: %s\n' "$built_server" >&2; exit 1; }
cp "$built_server" "$scratch/work_server"

tauri=$repository/node_modules/@tauri-apps/cli/tauri.js
if [[ ! -f $tauri ]]; then
    (cd "$repository" && npm ci --ignore-scripts)
fi

# macOS needs an .icns; derive it from the checked-in PNG the same way icon.ico was made.
node "$tauri" icon "$desktop/src-tauri/icons/icon.png" --fit contain -o "$scratch/icons" >/dev/null
[[ -f $scratch/icons/icon.icns ]] || { printf 'Tauri did not produce icon.icns.\n' >&2; exit 1; }

node -e '
const [overlay, server, icns, png] = process.argv.slice(1);
const config = {
  build: { beforeBuildCommand: "" },
  bundle: { targets: ["app"], icon: [icns, png], resources: { [server]: "work_server" } },
};
require("fs").writeFileSync(overlay, JSON.stringify(config, null, 2));
' "$scratch/macos.json" "$scratch/work_server" "$scratch/icons/icon.icns" "$scratch/icons/128x128@2x.png"

cd "$desktop"
node "$repository/node_modules/typescript/bin/tsc" --noEmit
node "$repository/node_modules/vite/bin/vite.js" build
tauri_arguments=(build --bundles app --config "$scratch/macos.json")
$preview && tauri_arguments+=(--debug)
tauri_arguments+=(-- --locked)
node "$tauri" "${tauri_arguments[@]}"

bundle_dir=$desktop/src-tauri/target/$profile/bundle/macos
app="$bundle_dir/Decepticon OSS Desktop.app"
[[ -x $app/Contents/Resources/work_server ]] || { printf 'The bundle has no work_server: %s\n' "$app" >&2; exit 1; }
printf '%s\n' "$app"
