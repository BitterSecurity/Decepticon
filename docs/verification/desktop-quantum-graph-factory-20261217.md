# Shared Quantum graph factory verification

The source port started from remote `main` at `d74ef5719ff6d1e061a4554bb0af37b0a1ec999b` and was rebased onto `5b1cca5c2dbef5227897b6fb59da6e09096ec37b`. It moves coordinator and standard specialist construction into the runtime library while the API binary retains registration, environment setup, planning, Intake, and its legacy OpenShell adapter.

The latest main added `decepticon_intake` after the original factory PR. The port preserves that registration in `server.rs`. No desktop caller or Start control is added.

| Local check, 2026-12-17 | Result |
| --- | --- |
| `cargo fmt --manifest-path runtime/quantum-agent/Cargo.toml --all --check` | Exit 0. |
| `git diff --check` | Exit 0. |
| `bash scripts/dev-rust.sh --focused check -p decepticon-quantum-runtime --bin server` | Exit 75 before compilation. Windows C: had 4.8 GiB free against the 5 GiB shared-slot floor; WSL had 755.8 GiB against the 20 GiB floor. |

No Rust compile or runtime result is claimed at this head. The factory still requires a protected work binding, event sink, checkpoint sink, and repeated OpenShell admission before desktop Start can use it. See [the design](../design/desktop-quantum-graph-factory.md).

An independent source review after the port found no blocking defect in the graph ownership or API registration. It did not substitute for Rust compilation and tests.
