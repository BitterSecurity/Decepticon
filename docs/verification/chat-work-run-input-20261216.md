# Claimed work run input verification

The focused test creates a synthetic approved work, checks the interview messages and sandbox path in the prepared input, and rejects a different generation. The test is added but has not run because the shared build slot exits before Cargo starts.

On 2026-12-16, `cargo fmt --manifest-path runtime/quantum-agent/Cargo.toml --all -- --check`, `cargo metadata --manifest-path runtime/quantum-agent/Cargo.toml --no-deps --format-version 1`, and `git diff --check` passed. `bash scripts/dev-rust.sh --focused check -p decepticon-quantum-runtime` exited 75 before compilation because C: had 1.3 GiB free against the shared 5 GiB floor; WSL had 747.7 GiB. Rust compilation, the focused test, and native OpenShell execution remain unverified.
