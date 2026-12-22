#!/usr/bin/env bash
set -euo pipefail

: "${DECEPTICON_OPENSHELL_ENDPOINT:?set DECEPTICON_OPENSHELL_ENDPOINT}"
: "${DECEPTICON_OPENSHELL_IMAGE:?set DECEPTICON_OPENSHELL_IMAGE}"

repo_root=$(git rev-parse --show-toplevel)
exec bash "$repo_root/scripts/dev-rust.sh" --focused test \
    -p decepticon-quantum-runtime \
    sandbox_scanner::tests::live_openshell_scanner_graph \
    --lib -- --ignored --exact
