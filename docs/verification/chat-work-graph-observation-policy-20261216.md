# Work graph observation policy verification

Source scope: `agent.rs`, `execution_graph.rs`, the legacy API server constructor and the library export. The coordinator and delegated specialists read the same environment policy. The API server explicitly chooses `LegacyWorkspaceFile`; direct agent builders retain it by default.

On 2026-12-16, `cargo fmt --manifest-path runtime/quantum-agent/Cargo.toml --all -- --check` passed and `git diff --check` passed. `bash scripts/dev-rust.sh --focused check -p decepticon-quantum-runtime` exited 75 before compilation because Windows C: had 1.6 GiB free against the shared coordinator's 5 GiB floor. WSL had 748.1 GiB free. No Cargo compile or native desktop result is claimed.

Native desktop execution is unavailable until the trusted Start caller, work-bound tools and model configuration exist. This change does not demonstrate a completed run or a real sandbox tool call.
