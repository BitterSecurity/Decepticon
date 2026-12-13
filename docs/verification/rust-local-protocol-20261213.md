# Rust Quantum local protocol verification

Source baseline: Decepticon OSS `b9aa89ae7f42029c2bc82a768101cc9410b0f45a`.
Task worktree: `feat/quantum-local-protocol`.

## Contract measured

`GET /_decepticon/local/protocol` is a read-only Axum route in the Rust
Quantum server. The integration test binds a real loopback listener, calls the
route through `reqwest`, and compares the complete status and JSON response.
It advertises only the two operator routes present at this revision. It does
not attempt a model call, engagement start, thread read, service ownership check
or installed Manul flow.

## Local checks

Pending. Record the exact source head, command, exit status and output here
before changing this PR to ready for review.

## Compatibility and limits

Existing clients are unaffected because this adds a GET route. A client that
does not recognize schema version 1 must report unsupported protocol. The
response is metadata, not authenticated installation identity or an execution
grant. The default Python service and CLI/TUI routing are unchanged. There is
no release or deployment in this task.
