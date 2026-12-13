# Per-worktree Rust target isolation: local verification (2026-12-13)

Issue: [#1327](https://github.com/BitterSecurity/Decepticon/issues/1327)

## Defect reproduction (before the fix)

A minimal two-worktree Cargo project with the same package name and divergent
sources was built into one shared `CARGO_TARGET_DIR`. `cargo test` in the
second worktree finished without recompiling and executed the first
worktree's test binary (`only_in_a ... ok`), even after the second worktree's
source was backdated. The same failure mode was reported against
`scripts/dev-rust.sh` in #1327, where `cargo test --test operator_api` in one
branch executed an older integration-test executable from another worktree.

On the unmodified wrapper, the new regression test
`test_main_and_linked_worktree_get_distinct_targets` failed: both worktrees
printed the same `--print-target-dir` path.

## What changed

`scripts/dev-rust.sh` derives the default `CARGO_TARGET_DIR` per worktree:

- Main worktree: `decepticon-cargo-target` in the Git common directory
  (unchanged name, so an existing verified cache stays valid).
- Linked worktree:
  `decepticon-cargo-target-<worktree-name>-<12 hex of sha256(canonical path)>`.

Downloaded crates remain shared in `CARGO_HOME` (outside the target
directory); only build outputs that encode source-tree identity are
separated. The build-slot coordinator, incremental/jobs/debug defaults, and
the explicit `CARGO_TARGET_DIR` override are unchanged. The wrapper never
deletes or prunes caches; a removed worktree's target directory is left for
manual pruning.

## Commands run

- `bash -n scripts/dev-rust.sh` and `shellcheck scripts/dev-rust.sh`: clean.
- `scripts/dev-rust.sh --print-target-dir` from the main worktree, from this
  task worktree, and from a second linked worktree: distinct paths; the main
  worktree path matches the legacy name.
- `scripts/dev-rust.sh --print-target-dir extra`: exits 2 with usage.
- `CARGO_TARGET_DIR=/tmp/op-chosen scripts/dev-rust.sh --print-target-dir`:
  prints the override unchanged.
- `uv run pytest tests/ci/test_dev_rust_worktree_target.py -q`: 5 passed.
  The integration case builds divergent `wt_sentinel` integration tests
  through the wrapper in two scratch worktrees (same package name and
  layout, std-only crate) and checks each worktree runs only its own test.
  A first version built the real `decepticon-quantum-runtime` crate and
  failed locally with `Disk quota exceeded` while compiling its dependency
  tree into the new per-worktree target; that is an environment limit, not
  a wrapper failure, so the committed proof uses the scratch crate. The
  unit cases (distinct paths, stability, override, usage exit) need no
  cargo build.

## Limits

- The integration case is marked `integration`; it needs cargo on PATH and
  skips cleanly without it. It does not build the real quantum-agent
  dependency tree (several GiB, plus a network fetch for the
  `openshell-sdk` git dependency on a cold `CARGO_HOME`).
- Disk growth: one target directory per active worktree instead of one per
  clone. Registry/git caches under `CARGO_HOME` are not duplicated. Expected
  growth is roughly one additional built workspace per concurrent worktree;
  not measured on a full Decepticon build in this change. [INFERENCE]
- Two worktrees with the same basename under different parents still get
  distinct suffixes because the hash covers the full canonical path.
- An explicit shared `CARGO_TARGET_DIR` override reintroduces the staleness
  risk; that remains an operator choice and is documented as such.
