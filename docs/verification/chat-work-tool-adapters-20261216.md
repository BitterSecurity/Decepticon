# Work tool adapter verification

On 2026-12-16, `cargo fmt --manifest-path runtime/quantum-agent/Cargo.toml --all -- --check` and `git diff --check` passed. `bash scripts/dev-rust.sh --focused check -p decepticon-quantum-runtime` exited 75 before compilation. Windows C: had 1.5 GiB free against the shared 5 GiB floor; WSL had 747.9 GiB free. Rust tests and native OpenShell behavior are unverified.

Source checks cover the exact `/workspace` guard shared by the file backend and all daemon tools. Unit tests added for missing, nested and host paths have not run. There is no desktop Start command or real claimed-work tool call in this change.
