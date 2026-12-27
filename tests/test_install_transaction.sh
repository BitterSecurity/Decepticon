#!/usr/bin/env bash
# Synthetic installer failures; no network or installed files are touched.
set -euo pipefail
installer="$(cd "$(dirname "$0")/.." && pwd)/scripts/install.sh"
fixture="$(mktemp -d)"
trap 'rm -rf -- "$fixture"' EXIT
mkdir -p "$fixture/bin" "$fixture/home"
printf old-binary > "$fixture/bin/decepticon"
printf '2.2.2\n' > "$fixture/home/.version"

run_case() {
    local mode="$1"
    if INSTALLER="$installer" FIXTURE="$fixture" MODE="$mode" bash -c '
        source <(sed "\$d" "$INSTALLER")
        DECEPTICON_VERSION="3.0.0-rc"
        RELEASE_BASE="https://invalid.example"
        curl() {
            local output="${@: -1}"
            printf candidate-binary > "$output"
            [[ "$MODE" != download ]]
        }
        verify_launcher_binary() { [[ "$MODE" != checksum ]]; }
        if [[ "$MODE" == marker ]]; then
            mv() {
                if [[ "${@: -1}" == "$FIXTURE/home/.version" ]]; then return 1; fi
                command mv "$@"
            }
        fi
        install_launcher_and_marker "$FIXTURE/bin" "$FIXTURE/home"
    ' >/dev/null 2>&1; then
        echo "expected $mode failure" >&2
        exit 1
    fi
    [[ "$(cat "$fixture/bin/decepticon")" == old-binary ]]
    [[ "$(cat "$fixture/home/.version")" == 2.2.2 ]]
    [[ -z "$(find "$fixture/bin" "$fixture/home" \( -name '*.download.*' -o -name '.version.tmp.*' -o -name '.decepticon.rollback.*' \))" ]]
}
run_case download
run_case checksum
run_case marker
printf old-binary > "$fixture/linked-launcher"
ln -sf "$fixture/linked-launcher" "$fixture/bin/decepticon"
run_case marker
[[ -L "$fixture/bin/decepticon" ]]
[[ "$(cat "$fixture/linked-launcher")" == old-binary ]]
INSTALLER="$installer" FIXTURE="$fixture" bash -c '
    source <(sed "\$d" "$INSTALLER")
    DECEPTICON_VERSION="3.0.0-rc"
    RELEASE_BASE="https://invalid.example"
    curl() { printf candidate-binary > "${@: -1}"; }
    verify_launcher_binary() { return 0; }
    install_launcher_and_marker "$FIXTURE/bin" "$FIXTURE/home"
' >/dev/null
[[ "$(cat "$fixture/bin/decepticon")" == candidate-binary ]]
[[ "$(cat "$fixture/home/.version")" == 3.0.0-rc ]]
echo 'PASS: shell installer stages binary and marker across download, checksum and marker failures'
