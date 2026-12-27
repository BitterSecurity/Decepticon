#!/usr/bin/env bash
# Builds dist/ for worker.mjs. Needs the wasm32-unknown-unknown target and
# `cargo install wasm-bindgen-cli` in the version that Cargo.toml names.
set -euo pipefail
cd "$(dirname "$0")"
cargo build --locked --release --target wasm32-unknown-unknown
target="${CARGO_TARGET_DIR:-target}"
wasm-bindgen --target web --no-typescript --out-dir dist --out-name gateway \
  "$target/wasm32-unknown-unknown/release/decepticon_telemetry_gateway.wasm"
