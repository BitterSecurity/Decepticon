# Private local chat work service

This change puts the existing Rust `WorkStore` behind a private loopback
service for desktop chat work creation and recovery. The first user message
and work row commit together. `work_server` reads exactly 32 secret bytes
from stdin, binds `127.0.0.1` on a selected port, and announces that port
only after the store and listener open. Every HTTP route requires the secret
as a lowercase hex header. The service exposes work and first-message views,
pagination, and explicit path provisioning. It cannot start an agent or
approve RoE.

## Local verification

The source worktree started from `main` `56d95b56`. Native Cargo used
`C:\Users\<user>\AppData\Local\decepticon-quantum-target` through the shared
build slot.

| Check | Result |
| --- | --- |
| Linux `bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime --test work_service_local -- --nocapture` | 2 passed. |
| Native Windows `cargo.exe +1.100 test --locked --test work_service_local -- --nocapture` through `with-build-slot` | 2 passed against a real loopback process and the retained native test executable. |
| `bash scripts/dev-rust.sh fmt --all -- --check` and `git diff --check` | Passed. |
| Linux focused Clippy for the library, `work_server`, and service test with `-D warnings` | Passed after measured C: recovery. The first attempt returned 75 before Cargo ran. C: then had 4.5 GiB free against the 5 GiB floor; WSL had 757.4 GiB free against 20 GiB. |
| Native Windows `cargo.exe +1.100 clippy --locked --lib --bin work_server -- -D warnings` through `with-build-slot` | Passed. |

The integration tests cover unauthenticated reads and writes, idempotent
first-message retry, conflicting request IDs, separate work recovery after
restart, explicit provisioning, an exact 32-byte bootstrap secret, the
maximum escaped JSON envelope, and a `413` response beyond the body cap.
Independent source review found no merge blocker and did not rerun tests.
The C: recovery measurement before the successful Linux retry was
7,337,730,048 free bytes. No shared Cargo cache or verified executable was
deleted. The local headroom record is under
`~/.local/state/storage-maintenance/decepticon-local-service-headroom-20261217.md`.

The service is not connected to Tauri. Before desktop host integration, the
host must enforce one service process per home and discard the child port and
token when that process exits. There was no live OpenShell, RoE approval,
sandbox, or rendered desktop flow in this check.
