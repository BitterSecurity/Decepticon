# Native work stdio transport verification

## Local checks on 2026-12-16

- `bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime --test work_server_stdio`: 2/2 passed on Linux in 37.90s. Both tests launch the real `work_server --stdio` binary. The first checks idempotent create, conflicting retry, list, get, first-message recovery, invalid page, provisioning, pipe EOF exit and same-home restart. The second sends a 1 MiB message encoded as six-byte JSON escapes, then checks malformed operation, oversized frame length and truncated frame fail closed, followed by a successful same-home restart.
- `cargo fmt --manifest-path runtime/quantum-agent/Cargo.toml --all` and the Tauri manifest equivalent completed.
- The shared build coordinator returned 75 for the Tauri compile: Windows C: 4.4 GiB free, below its 5 GiB floor; WSL: 751.0 GiB free. Native Tauri compile/real-child flow and native Windows server process tests are pending this host resource gate. No claim is made that those checks passed.

## Limits

The real Linux process suite proves the pipe protocol, storage behavior and lease release. The Tauri host code has not yet been compiled or exercised against a real child at this head, and the Windows process path has not yet been run. The existing standalone authenticated loopback mode is preserved; this change only moves the Tauri Work path to pipes. No package or release validation is represented here.
