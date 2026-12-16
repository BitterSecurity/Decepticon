# Desktop run intent local verification

The source unit adds schema v7 and `WorkStore` intent create/read only. It exposes no stdio, Tauri, agent, or OpenShell caller. A pending record is inert.

`cargo +1.100 fmt --manifest-path runtime/quantum-agent/Cargo.toml --all -- --check` and `git diff --check` are the source gates. The affected Rust test command is `bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime work_store::run_intent::tests --lib`.

On 2026-12-16, the shared build coordinator returned exit 75 before compilation: Windows C: 3.7 GiB free, below its 5 GiB requirement; WSL 750.3 GiB free, above its 20 GiB requirement. Rust tests, native Windows packaging, and live OpenShell behavior are therefore unverified. Do not treat this unit as execution-ready or PR-ready.
