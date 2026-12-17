# Local Work attach verification

Status: implementation in progress, 2026-12-17. The current branch adds a
Linux Unix socket and a Windows named pipe to the existing `work_server`.
Both use the same Work routes as the private loopback service. The attach
transport does not return the loopback bearer secret.
The unauthenticated route builder is crate-private. The public local serve
function consumes a `LocalListener` that validates the OS endpoint before
accepting a connection.

| Check | Result |
| --- | --- |
| `cargo +1.100 fmt --manifest-path runtime/quantum-agent/Cargo.toml --all -- --check` | Passed after formatting. |
| `git diff --check` | Passed. |
| `bash scripts/dev-rust.sh --focused check -p decepticon-quantum-runtime --bin work_server` | Exit 75 before Cargo compilation. Windows C: had 2.6 GiB free against the shared 5 GiB floor; WSL had 751.0 GiB free against 20 GiB. |

The new `work_service_local` integration cases are written but have not run.
One case uses a home longer than the Linux Unix socket path limit, checks
that the legacy HTTP port still responds, and attaches through a shorter
OS-protected runtime path. If neither `/run/user/<uid>` nor the validated
private `/tmp` fallback is available, `work_server` keeps HTTP and disables
local attach. A second case holds that Work's socket from another process and
checks that the authenticated HTTP route still responds with an attach
diagnostic. These tests are pending a compiled exact-head binary.
Linux and native Windows compilation, a second client process, pipe ACL,
same-home launch race, stale endpoint replacement, and packaged desktop use
remain unverified. The Windows endpoint derives its name from the canonical
home and current user SID; the pipe creation uses an explicit protected DACL
and rejects remote clients. macOS has no attach transport in this first slice.
Keep this work out of a merge-ready PR until the platform tests and real
multi-client flows pass.
