#!/usr/bin/env bash
set -euo pipefail

script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
workspace=$(CDPATH= cd -- "$script_dir/.." && pwd)
repository=$(CDPATH= cd -- "$workspace/../.." && pwd)
check_only=0
if [[ ${1:-} == --check ]]; then
    check_only=1
    shift
fi
out_dir=${1:-$workspace/dist}
desktop_target=${CARGO_TARGET_DIR:-$workspace/target}

[[ -f "$workspace/Cargo.toml" && -f "$workspace/Cargo.lock" && -f "$workspace/README.md" ]] || {
    printf 'Desktop workspace files are missing under %s.\n' "$workspace" >&2
    exit 1
}
[[ -f "$repository/runtime/quantum-agent/Cargo.toml" ]] || {
    printf 'work_server manifest is missing under %s.\n' "$repository" >&2
    exit 1
}
[[ -f "$repository/LICENSE" && -x "$repository/scripts/dev-rust.sh" ]] || {
    printf 'Repository license or Rust build wrapper is missing under %s.\n' "$repository" >&2
    exit 1
}
command -v cargo >/dev/null 2>&1 || {
    printf 'cargo is required to package the desktop app.\n' >&2
    exit 1
}

if (( check_only )); then
    if [[ $(uname -s) == Darwin ]]; then
        command -v ditto >/dev/null 2>&1 || {
            printf 'ditto is required to create the macOS app archive.\n' >&2
            exit 1
        }
        printf 'macOS package preflight passed; output directory: %s; embedded server: Contents/Resources/work_server\n' "$out_dir"
    else
        printf 'macOS package paths and shared tools are valid; native macOS/ditto checks are unavailable on %s; embedded server: Contents/Resources/work_server.\n' "$(uname -s)"
    fi
    exit 0
fi

if [[ $(uname -s) != Darwin ]]; then
    printf 'This package script requires macOS. Use --check for path validation.\n' >&2
    exit 1
fi

CARGO_TARGET_DIR="$desktop_target" "$repository/scripts/dev-rust.sh" +1.100 build \
    --locked --release --bin work_server
CARGO_TARGET_DIR="$desktop_target" cargo build --locked --release \
    --manifest-path "$workspace/Cargo.toml" -p decepticon-ui

server="$desktop_target/release/work_server"
desktop="$desktop_target/release/decepticon-ui"
[[ -x $server ]] || { printf 'Built work_server is missing: %s\n' "$server" >&2; exit 1; }
[[ -x $desktop ]] || { printf 'Built decepticon-ui is missing: %s\n' "$desktop" >&2; exit 1; }

scratch=$(mktemp -d "${TMPDIR:-/tmp}/decepticon-desktop-rs.XXXXXX")
trap 'rm -rf "$scratch"' EXIT
app="$scratch/Decepticon Desktop.app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources" "$out_dir"
cp "$desktop" "$app/Contents/MacOS/decepticon-ui"
cp "$server" "$app/Contents/Resources/work_server"
cp "$repository/LICENSE" "$app/Contents/Resources/LICENSE"
cp "$workspace/README.md" "$app/Contents/Resources/README.md"
chmod +x "$app/Contents/MacOS/decepticon-ui" "$app/Contents/Resources/work_server"
cat > "$app/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleExecutable</key><string>decepticon-ui</string>
    <key>CFBundleIdentifier</key><string>org.decepticon.desktop-rs</string>
    <key>CFBundleName</key><string>Decepticon Desktop</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>0.1.0</string>
</dict>
</plist>
PLIST

archive="$out_dir/decepticon-desktop-macos.zip"
ditto -c -k --keepParent "$app" "$archive"
printf '%s\n' "$archive"
