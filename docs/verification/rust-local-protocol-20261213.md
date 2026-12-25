# Rust Quantum local protocol verification

Source baseline: Decepticon OSS `b9aa89ae7f42029c2bc82a768101cc9410b0f45a`.
Task worktree: `feat/quantum-local-protocol`.

## Contract measured

`GET /_decepticon/local/protocol` is a read-only Axum route in the Rust
Quantum server. The integration test binds a real loopback listener, calls the
route through `reqwest`, and compares the complete status and JSON response.
It advertises only the two operator routes present at this revision. It does
not attempt a model call, engagement start, thread read, service ownership check
or installed desktop flow.

## Local checks

- On source commit `2974c3fc`, `bash scripts/dev-rust.sh --focused test -p
  decepticon-quantum-runtime --test operator_api` acquired the shared build
  slot and exited 0. The real loopback route and the two existing operator
  routes passed: 3 passed, 0 failed, 1 ignored. The ignored test needs Node.js
  24 for the TypeScript CLI scope import and is outside this metadata route.
- `cargo +1.100 fmt --all -- --check` exited 0, as did `git diff --check`.
- A first `bash scripts/dev-rust.sh clippy -p decepticon-quantum-runtime
  --all-targets -- -D warnings` request waited behind another task's full
  build and was cancelled before Cargo started (exit 130). The same command
  then acquired the shared slot on source commit `b33ef41e` and exited 0;
  Cargo finished in 29.49 seconds with `-D warnings` and no diagnostics.

## Compatibility and limits

Existing clients are unaffected because this adds a GET route. A client that
does not recognize schema version 1 must report unsupported protocol. The
response is metadata, not authenticated installation identity or an execution
grant. The default Python service and CLI/TUI routing are unchanged. There is
no release or deployment in this task.
