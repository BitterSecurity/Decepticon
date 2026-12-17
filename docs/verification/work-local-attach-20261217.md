# Local Work attach verification

Status: implementation in progress, 2026-12-17. The current branch adds a
Linux Unix socket and a Windows named pipe to the existing `work_server`.
Both use the same Work routes as the private loopback service. The attach
transport does not return the loopback bearer secret.

| Check | Result |
| --- | --- |
| `cargo +1.100 fmt --manifest-path runtime/quantum-agent/Cargo.toml --all -- --check` | Passed after formatting. |
| `git diff --check` | Passed. |
| `bash scripts/dev-rust.sh --focused check -p decepticon-quantum-runtime --bin work_server` | Exit 75 before Cargo compilation. Windows C: had 2.6 GiB free against the shared 5 GiB floor; WSL had 751.0 GiB free against 20 GiB. |

The new `work_service_local` integration cases are written but have not run.
Linux and native Windows compilation, a second client process, pipe ACL,
same-home launch race, stale endpoint replacement, and packaged desktop use
remain unverified. The Windows endpoint derives its name from the canonical
home and current user SID; the pipe creation uses an explicit protected DACL
and rejects remote clients. macOS has no attach transport in this first slice.
Keep this work out of a merge-ready PR until the platform tests and real
multi-client flows pass.
