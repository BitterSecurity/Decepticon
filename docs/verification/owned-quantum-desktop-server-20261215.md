# Owned Quantum desktop server verification · 2026-12-15

Base: Decepticon OSS `origin/main` at `37498c82d828f00a3c81211ae6f0ae5fa859e984`. This worktree adds an opt-in `desktop_server` binary. The default Python service and regular Rust `server` binary are not switched to this mode.

| Check | Result |
| --- | --- |
| `bash scripts/dev-rust.sh --focused check -p decepticon-quantum-runtime --bin desktop_server` | Exit 0. The build reported one `dead_code` warning for the regular `server::main` included as a module in the new binary. |
| `bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime --lib owned_api` | Exit 0; 3 tests passed. They cover exact scope filtering, a signed page from the shared session store, and authentication on both the owned route and a core Quantum route. |
| `bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime --bin server` | Exit 0; all 3 existing regular-server unit tests passed after extracting its setup function. |
| `bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime --test kg_partial_startup` | Exit 0; the existing live regular-server startup test passed. |
| `bash scripts/dev-rust.sh fmt --all -- --check` and `git diff --check` | Both exited 0. |
| `bash scripts/dev-rust.sh build -p decepticon-quantum-runtime --bin desktop_server` | Exit 0 after the auth-header logging exclusion was added. The resulting local Linux debug binary has SHA-256 `2033ae8fa58aaf01514da708f5c57450f5a16d0c0a5ff6544c97e77819f2bea3`. It is not a Windows installer or production release. |
| Live local process and API | The final binary received 32 startup bytes over stdin and bound a free IPv4 loopback port. `/ok` returned 200. An authenticated `POST /threads` created one `local-review` session; unauthenticated `GET /_decepticon/owned/sessions` returned 401. The authenticated page returned 200 with one matching row and the requested nonce; an independent Python HMAC-SHA256 calculation over the canonical JSON matched the response MAC. The process and temporary test files were removed. |

The first live attempt exited because the default planning root `/workspace` was absent on the host. The successful attempt supplied a temporary existing planning root. It used an inert model URL and did not run an agent or make a model request. The live check proves the signed session path and authentication in one Linux process. It does not prove native desktop child ownership, port-owner checks, replay rejection in the host, persistence after restart, run permissions, Windows packaging or a provider-backed run. Those acceptance items remain in the [design](../design/quantum-owned-local-session.md).
