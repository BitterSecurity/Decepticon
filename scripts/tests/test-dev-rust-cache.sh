#!/usr/bin/env bash
set -euo pipefail

repo_root=$(git rev-parse --show-toplevel)
temp_parent=${TMPDIR:-/dev/shm}
if [[ ! -d $temp_parent ]]; then temp_parent=/tmp; fi
fixture=$(mktemp -d "$temp_parent/decepticon-cargo-cache.XXXXXX")
trap 'rm -rf "$fixture"' EXIT

mkdir -p "$fixture/dependency/src" "$fixture/a/runtime/quantum-agent/src" "$fixture/a/scripts"
cat >"$fixture/dependency/Cargo.toml" <<'EOF'
[package]
name = "cache_dep"
version = "0.1.0"
edition = "2024"
EOF
printf 'pub fn value() -> u8 { 7 }\n' >"$fixture/dependency/src/lib.rs"
cat >"$fixture/a/runtime/quantum-agent/Cargo.toml" <<EOF
[package]
name = "cross_tree_probe"
version = "0.1.0"
edition = "2024"

[dependencies]
cache_dep = { path = "$fixture/dependency" }
EOF
printf '#[test] fn a_marker() { assert_eq!(cache_dep::value(), 7); }\n' >"$fixture/a/runtime/quantum-agent/src/lib.rs"
cp "$repo_root/scripts/dev-rust.sh" "$repo_root/scripts/cargo" "$fixture/a/scripts/"
chmod +x "$fixture/a/scripts/"*
git -C "$fixture/a" init -q
git -C "$fixture/a" -c user.name=Probe -c user.email=probe@example.invalid add .
git -C "$fixture/a" -c user.name=Probe -c user.email=probe@example.invalid commit -qm init
git -C "$fixture/a" worktree add -qb other "$fixture/b"
printf '#[test] fn b_marker() { assert_eq!(cache_dep::value(), 7); }\n' >"$fixture/b/runtime/quantum-agent/src/lib.rs"
touch -t 200001010000 "$fixture/a/runtime/quantum-agent/src/lib.rs"

export CARGO_TARGET_DIR=$fixture/shared-target
export CARGO_INCREMENTAL=0
slot=${DECEPTICON_BUILD_SLOT:-${HOME:-}/.local/bin/with-build-slot}
run_cargo() {
    if [[ -f $slot ]]; then
        bash "$slot" --focused cargo +1.100 "$@"
    else
        cargo +1.100 "$@"
    fi
}
run_dev() {
    local worktree=$1
    shift
    (cd "$worktree" && bash scripts/dev-rust.sh --focused +1.100 "$@")
}

run_cargo test --offline --lib --manifest-path "$fixture/b/runtime/quantum-agent/Cargo.toml" -- --list >"$fixture/direct-b.log" 2>&1
run_cargo test --offline --lib --manifest-path "$fixture/a/runtime/quantum-agent/Cargo.toml" -- --list >"$fixture/direct-a.log" 2>&1
rg -q 'b_marker: test' "$fixture/direct-b.log"
rg -q 'b_marker: test' "$fixture/direct-a.log"
printf 'Direct shared-target test: stale B executable reproduced in A.\n'

run_dev "$fixture/b" test --offline --lib -- --list >"$fixture/fixed-b.log" 2>&1
run_dev "$fixture/a" test --offline --lib -- --list >"$fixture/fixed-a.log" 2>&1
rg -q 'b_marker: test' "$fixture/fixed-b.log"
rg -q 'a_marker: test' "$fixture/fixed-a.log"
if rg -q 'b_marker: test' "$fixture/fixed-a.log"; then exit 1; fi
if rg -q 'Compiling cache_dep' "$fixture/fixed-a.log"; then exit 1; fi
run_dev "$fixture/a" test --offline --lib -- --list >"$fixture/fixed-a-again.log" 2>&1
rg -q 'a_marker: test' "$fixture/fixed-a-again.log"
rg -q 'Compiling cross_tree_probe' "$fixture/fixed-a-again.log"
printf 'Every-call refresh: A executable correct after B and on repeat; external dependency reused.\n'

(cd "$fixture/a" && bash scripts/dev-rust.sh +1.100 build --offline --lib) >"$fixture/fixed-build-a.log" 2>&1
rg -q 'Compiling cross_tree_probe' "$fixture/fixed-build-a.log"
if rg -q 'Compiling cache_dep' "$fixture/fixed-build-a.log"; then exit 1; fi
printf 'Wrapped build: local crate compiled while external dependency was reused.\n'

touch "$fixture/b/runtime/quantum-agent/src/lib.rs"
run_cargo test --offline --lib --manifest-path "$fixture/b/runtime/quantum-agent/Cargo.toml" -- --list >"$fixture/raw-bypass.log" 2>&1
run_dev "$fixture/a" test --offline --lib -- --list >"$fixture/fixed-after-bypass.log" 2>&1
rg -q 'a_marker: test' "$fixture/fixed-after-bypass.log"
if rg -q 'b_marker: test' "$fixture/fixed-after-bypass.log"; then exit 1; fi
printf 'Raw Cargo bypass: next wrapped A call still rebuilt A.\n'

run_cargo clippy --offline --lib --manifest-path "$fixture/b/runtime/quantum-agent/Cargo.toml" -- -D warnings >"$fixture/direct-clippy-b.log" 2>&1
run_cargo clippy --offline --lib --manifest-path "$fixture/a/runtime/quantum-agent/Cargo.toml" -- -D warnings >"$fixture/direct-clippy-a.log" 2>&1
if rg -q 'Checking cross_tree_probe' "$fixture/direct-clippy-a.log"; then
    printf 'Direct Clippy unexpectedly rechecked A; baseline changed.\n' >&2
    exit 1
fi
printf 'Direct shared-target Clippy: stale A check reproduced.\n'

run_dev "$fixture/b" clippy --offline --lib -- -D warnings >"$fixture/fixed-clippy-b.log" 2>&1
run_dev "$fixture/a" clippy --offline --lib -- -D warnings >"$fixture/fixed-clippy-a.log" 2>&1
rg -q 'Checking cross_tree_probe' "$fixture/fixed-clippy-a.log"
if rg -q 'Checking cache_dep' "$fixture/fixed-clippy-a.log"; then exit 1; fi
printf 'Wrapped Clippy: A checked after B; external dependency reused.\n'

touch -t 200001010000 "$fixture/a/runtime/quantum-agent/src/lib.rs"
run_dev "$fixture/a" metadata --no-deps --format-version=1 >"$fixture/metadata.log" 2>&1
if [[ ! $fixture/a/runtime/quantum-agent/src/lib.rs -ot $fixture/dependency/src/lib.rs ]]; then exit 1; fi
(cd "$fixture/a" && bash scripts/dev-rust.sh --print-target-dir) >"$fixture/target-dir.log"
if [[ ! $fixture/a/runtime/quantum-agent/src/lib.rs -ot $fixture/dependency/src/lib.rs ]]; then exit 1; fi
printf 'Noncompiling queries: metadata and target-dir query left source timestamps unchanged.\n'
