# Local work service single-instance verification

`work_server` holds an exclusive OS lock on the protected
`state/engagements/.work-server.lock` file until the process exits. The lock is
acquired before the server announces a port. This unit does not connect Tauri,
approve RoE, run an agent, or create an OpenShell sandbox.

## Local results on 2026-12-17

| Check | Result |
| --- | --- |
| Linux focused `work_server_singleton` test through `scripts/dev-rust.sh --focused` | 2 passed. A real duplicate process exited without a port, a separate home ran concurrently, the original home restarted after exit, and a symlinked lock path was rejected without modifying its target. |
| Native Windows Cargo 1.100 `work_server_singleton` test through `with-build-slot` | 1 passed with a real Windows `work_server` child and Windows `.exe` test artifact. Same-home duplicate, separate home and restart cases passed. Compile 1m 08s; test 1.50s. |
| Linux focused Clippy for library, server binary and singleton test with `-D warnings` | Passed. |
| Native Windows Cargo 1.100 Clippy for library, server binary and singleton test with `-D warnings` through `with-build-slot` | Passed. |
| `cargo fmt --all -- --check` and `git diff --check` | Passed. |

The native target was
`C:\Users\<user>\AppData\Local\decepticon-quantum-target`. The retained test
artifact was
`C:\Users\<user>\AppData\Local\decepticon-quantum-target\debug\build\decepticon-quantum-runtime\a794f11ee3fd1476\out\work_server_singleton-a794f11ee3fd1476.exe`.

The lock coordinates participating servers. A Unix process with the same user
authority can unlink and replace the lock file, creating a different inode.
If a Tauri host exits unexpectedly while its server child survives, the child
retains the lease. Host child-lifetime supervision and discovery remain a
separate desktop integration task.
