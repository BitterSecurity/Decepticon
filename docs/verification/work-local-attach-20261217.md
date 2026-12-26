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
| [Hosted Rust all-target job at `a7f01700`](https://github.com/BitterSecurity/Decepticon/actions/runs/50012204755/job/154164668845) | Passed formatting, all-target check, tests, and Clippy. The `work_service_local` suite passed 7/7, including the Linux second-client, long-home, and occupied-socket cases. This is hosted Linux evidence, not local or Windows evidence. |
| [Hosted Quantum Agent image job at `a7f01700`](https://github.com/BitterSecurity/Decepticon/actions/runs/50012204755/job/154164668837) | Passed the Docker image build. This does not verify the local attach transport in a packaged desktop app. |

One integration case uses a home longer than the Linux Unix socket path limit, checks
that the legacy HTTP port still responds, and attaches through a shorter
OS-protected runtime path. If neither `/run/user/<uid>` nor the validated
private `/tmp` fallback is available, `work_server` keeps HTTP and disables
local attach. A second case holds that Work's socket from another process and
checks that the authenticated HTTP route still responds with an attach
diagnostic. These cases passed in the hosted Linux job.
Local Linux and native Windows compilation, pipe ACL, same-home launch race,
stale endpoint replacement, and packaged desktop use remain unverified. The
Windows endpoint derives its name from the canonical home and current user
SID. Pipe creation uses a protected DACL and rejects remote clients. The
2026-12-17 slice left macOS without attach transport. Later work adds a
Darwin Unix socket with peer UID checks. This record does not claim that
Darwin path was verified on 2026-12-17.
Keep this work out of a merge-ready PR until the platform tests and real
multi-client flows pass.

## Current-main validation attempt

The #1576 transport patch was applied to `main` `621c618f`. The merge
preserved the newer `model_inventory` module and the Windows token SID helper;
the local attach code uses the current user's SID from that helper. A targeted
`work-attach-windows.yml` workflow now runs the native Windows named-pipe
integration test. At `1c33b882`, [the Windows job](https://github.com/BitterSecurity/Decepticon/actions/runs/50111717134/job/154510166781)
passed the real `work_server` named-pipe create/list flow. The corresponding
[Linux Rust job](https://github.com/BitterSecurity/Decepticon/actions/runs/50111716500/job/154510331854)
also passed. The Windows test now additionally checks that a second process
cannot acquire the same home's server lease; that added assertion needs an
exact-head run. Local `cargo +1.100 fmt --all --check`,
actionlint v1.7.7, and diff checks passed. The focused local Cargo check exited
75 before compilation: C: had 1.5 GiB free against 5 required, and WSL had
758.7 GiB against 20 required. A simultaneous two-start race, cross-user ACL
challenge, and packaged Tauri client remain separate gates, not completed
evidence.
