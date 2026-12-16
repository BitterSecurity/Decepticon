# Desktop live admission source verification

Source scope: a noncreating `WorkSandboxResolver::observe_existing` and work-claim-bound `WorkAdmissionSource` readers. This unit exposes no transport, daemon, graph, native command or target-facing tool.

`cargo +1.100 fmt --manifest-path runtime/quantum-agent/Cargo.toml --all -- --check` and `git diff --check` passed. The focused command `bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime sandbox::work_admission::tests --lib` returned exit 75 before compilation on 2026-12-16. Windows C: had 3.4 GiB free, below the shared slot's 5 GiB floor; WSL had 750.1 GiB free. The Rust source is therefore uncompiled and its tests unrun.

Pure source tests cover owner and runtime identity mismatch and expiry clipped to the approved window. The existing resolver's inventory tests cover foreign and duplicate sandbox entries. Fake gateway behavior, native Tauri, real OpenShell and per-operation transport behavior remain unverified. Do not treat this source unit as execution-ready or PR-ready.
