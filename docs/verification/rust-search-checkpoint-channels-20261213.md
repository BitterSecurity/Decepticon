# Rust coordinator search checkpoint channels

## Scope

The Quantum coordinator graph registers the seven fields in Python's
`SearchRuntimeState`. The fields are absent from the public graph input. The
`search_task_events` reducer rejects a task key reassigned to another objective.
The `search_recovery_events` reducer keeps unrelated keys and uses the latest
status for a repeated key. Other roles do not register these fields.

This change does not create a search session, register artifact or search tools,
publish documents through OpenShell, or import Python checkpoints. Python remains
the default service.

## Local verification

Run from this task worktree on 2026-12-13 with Rust 1.100 and the repository's
shared Cargo target and build slot:

```text
cargo +1.100 fmt --all --manifest-path runtime/quantum-agent/Cargo.toml -- --check
bash scripts/dev-rust.sh --focused test --locked --lib search::runtime::tests -- --nocapture
bash scripts/dev-rust.sh --focused clippy --locked --lib -- -D warnings
bash scripts/dev-rust.sh test --locked --lib
git diff --check
```

The focused tests passed 3 of 3. The full library suite passed 424 tests with
15 pre-existing live-environment tests ignored. Clippy, Rustfmt, and
`git diff --check` passed. The graph test supplied all seven fields in an
external request and confirmed that none appeared in the returned graph state. It also
confirmed that a specialist graph has none of the seven channels. The reducer
tests exercised the channels installed on the built coordinator graph.

No live model, OpenShell, API checkpoint resume, or CLI/TUI flow was measured
for this channel-only change. Those remain part of issue #1309 and the v3.0.0
release gate in issue #1254.
