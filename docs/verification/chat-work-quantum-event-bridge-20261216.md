# Work Quantum event bridge verification

Source head: `23fa0823` with the single-use invocation follow-up.

- `cargo fmt --manifest-path runtime/quantum-agent/Cargo.toml --all`: passed.
- `cargo metadata --offline --locked --no-deps --format-version 1 --manifest-path runtime/quantum-agent/Cargo.toml`: passed.
- `git diff --check`: passed.
- `bash scripts/dev-rust.sh --focused check -p decepticon-quantum-runtime`: exit 75 before compilation. Windows C: had 2.3 GiB free; the shared build slot requires 5 GiB.

The new tests, Rust compile, event ordering under load, cancellation during a real tool call, SQLite writer contention, and packaged Windows Tauri flow remain unverified. No desktop Start command or UI event reader is enabled by this change.
Follow-up source review found duplicate invocation through two checkpoint handles and a stale final assistant candidate. The v10 one-time invocation ledger and latest-root reply projection address those findings. Focused source tests now cover duplicate start across store reopen, v9-to-v10 migration, and array-form and stale reply projection. Cargo and native results still require the shared build slot.
