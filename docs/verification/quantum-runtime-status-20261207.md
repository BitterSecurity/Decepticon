# Quantum runtime status event, 2026-12-07

PR [#1302](https://github.com/BitterSecurity/Decepticon/pull/1302) was measured on the current source after commit `1b9ed0d301d8c71f7aa1e52e8b9c584aabeddf0a` (the evidence edit only changes documentation). Rust 1.100 was used offline through the shared build coordinator.

- `cargo test --locked --offline --all-targets --quiet`: 354 library tests passed, six ignored; two server tests, four time-window tests, and one operator API test passed. One live-model test was ignored because this run had no provider key.
- `cargo clippy --locked --offline --all-targets -- -D warnings`, `cargo fmt --all -- --check`, and `git diff --check`: passed.
- The `server` binary built locally. With a disposable loopback Chat Completions responder and key, `GET /ok` returned HTTP 200, `/assistants/search` returned 21 assistants, and stateless `POST /runs/stream` with `stream_mode=["custom","values"]` returned HTTP 200.
- The SSE stream contained one `event: custom` with `{"type":"runtime_status","agent":"decepticon","model":"smoke/model","effort":"provider default","autocompact":"auto","context_tokens":12,"context_window":null}` before the values event containing the mock assistant answer. The focused graph test also observed the status event before both primary and fallback attempts, followed by `model_fallback_engaged`.
- After building the repository's `@decepticon/streaming` workspace package, the affected CLI `runControls`, `RuntimeFooter`, and `useAgent` test files passed (79 tests). CLI TypeScript `typecheck` also passed. The first attempt before building that workspace package failed at module resolution and did not run the hook tests.

This verifies local API event delivery with a mock model and CLI component behavior. It does not measure a real provider, OpenShell, the Docker image, or a live interactive CLI/TUI session. The default Compose service remains Python.
