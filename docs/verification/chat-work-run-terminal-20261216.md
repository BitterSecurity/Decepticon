# Work run terminal transition verification

The source tests cover a never-started claim, a wrong generation, duplicate completion, event order, and `ended` state after reopening the work index. The event projector rejects root and nested graph interrupts, while an empty interrupt list remains valid. The terminal status and state update share one SQLite transaction.

The change awaits a focused Cargo test and native run. A source check cannot prove SQLite commit behavior or a real Quantum invocation. No desktop Start command is enabled by this change.

- `cargo fmt --manifest-path runtime/quantum-agent/Cargo.toml --all --check`: passed.
- `git diff --check`: passed.
- `cargo metadata --offline --locked --no-deps --format-version 1 --manifest-path runtime/quantum-agent/Cargo.toml`: passed.
- `bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime work_store::run_event::tests::completion_requires_invocation_and_commits_terminal_event_once`: exited 75 before compilation. Windows C: had 1.7 GiB free; the shared build slot requires 5 GiB.
