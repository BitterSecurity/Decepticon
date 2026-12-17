# Shared Quantum graph factory verification

The current integration starts from remote `main` at `98141e9b636ae7605b38f44c3e7e2804a36550e5`. It moves coordinator and standard specialist construction into the runtime library while the API binary retains registration, environment setup, planning, Intake, and its legacy OpenShell adapter.

The port preserves `decepticon_intake` registration and the later authenticated LiteLLM route inventory resolution in `server.rs`. Its only integration conflict was that route import. No desktop caller or Start control is added.

| Local check, 2026-12-18 | Result |
| --- | --- |
| `cargo fmt --manifest-path runtime/quantum-agent/Cargo.toml --all --check` | Exit 0. |
| `git diff --check` | Exit 0. |
| `bash scripts/dev-rust.sh --focused check -p decepticon-quantum-runtime --bin server` | Exit 75 before compilation. Windows C: had 1.4 GiB free against the 5 GiB shared-slot floor; WSL had 758.4 GiB against the 20 GiB floor. |

No Rust compile or runtime result is claimed at this head. The factory still requires a protected work binding, event sink, checkpoint sink, and repeated OpenShell admission before desktop Start can use it. See [the design](../design/desktop-quantum-graph-factory.md).

The original #1492 independent source review found no blocking defect in graph ownership or API registration. The current integration still needs exact-head compilation and review; the old verdict does not substitute for them.
