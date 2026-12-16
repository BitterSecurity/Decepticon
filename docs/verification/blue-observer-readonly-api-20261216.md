# Blue observer read-only pages and loopback API, 2026-12-16

This split continues the status-only observer in PR #1469 and credits the original contribution in PR #1459. It adds typed `sources`, `incidents`, and `events` pages and a fixed-loopback Axum observation service. CLI page limits are 1–100; event cursors must advance strictly and agree with `next_after`. Upstream records are filtered to bounded typed fields before JSON output. The server binds `127.0.0.1`, requires its actual Host header, denies Origin, transfer-encoding, body bytes, method overrides and all non-GET control routes, and emits no-store/nosniff headers. It never invokes an agent or a run endpoint.

## Local verification

| Check | Result |
| --- | --- |
| `bash scripts/dev-rust.sh build --locked --bin blue_observer` | Passed. |
| `python3 -B tests/ci/verify_rust_observation.py -v` | 12 passed against disposable loopback sensor/monitor fixtures, including pagination, malformed pages/cursors, denied controls, server bind/headers and upstream outages. |
| `python3 -B tests/ci/verify_rust_blue_status.py -v` | 4 passed after expanding the status-only command denial test to allow the new read-only commands. |
| `bash scripts/dev-rust.sh --focused clippy -p decepticon-quantum-runtime --bin blue_observer -- -D warnings` | Passed. |
| `bash scripts/dev-rust.sh fmt --all -- --check`, Ruff check/format, `git diff --check` | Passed. |

No live AutoBot services or desktop installer were exercised. Fixture tests prove the local reader and HTTP boundary only. The HTTP service is read-only and makes no claim that Blue observation is an execution or approval authority. Original PR #1459 remains open until both bounded slices are resolved.
