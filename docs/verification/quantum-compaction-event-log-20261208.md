# Quantum compaction event log, 2026-12-08

This measures [issue #1305](https://github.com/BitterSecurity/Decepticon/issues/1305) on the Rust Quantum API after [PR #1306](https://github.com/BitterSecurity/Decepticon/pull/1306) introduced the Harness 0.0.3 compaction observer. The Rust runtime now writes compaction events to the engagement workspace's `events.jsonl` through the same locked, symlink-safe append path as its model and tool events. The custom stream retains its existing event names; the file uses Python's `compact.summarization_skipped` name.

## Local source checks

- Rustfmt and `git diff --check` passed.
- Focused summarization tests: 6 passed. Focused event-log tests: 11 passed, one existing Docker-dependent test intentionally ignored. The tests cover success, fallback, missing workspace, nonfatal append failure, concurrent engagement files, and the existing symlink and hard-link protections.
- Locked serial library suite: 365 passed, six intentionally ignored.
- `cargo +1.100 build --locked --bin server` and `cargo +1.100 clippy --locked --all-targets -- -D warnings` passed in the shared build slot.

## API measurement

The exact locally built `server` executable ran with Ubuntu host glibc in a `bwrap` mount namespace that bound a disposable workspace at `/workspace`. A local Rust HTTP responder supplied OpenAI-compatible model responses. The API reported `/ok` HTTP 200 and started 21 graphs. Requests used `POST /runs/stream` with a 13-message history, `run_controls.autocompact=1024`, and `stream_mode=["custom","values"]`. The workspace paths were `/workspace/eng-success` and `/workspace/eng-skipped`.

| Case | Result | Custom SSE order | `events.jsonl` type order | Model calls |
| --- | --- | --- | --- | --- |
| Summary succeeds | HTTP 200, `mock answer` | `compact.start`, `compact.end` | `llm.call`, `compact.start`, `compact.end`, `llm.response` | One summary, one main |
| Summary returns HTTP 500 | HTTP 200, `mock answer` | `compact.start`, `summarization_skipped` | `llm.call`, `compact.start`, `compact.summarization_skipped`, `llm.response` | Nine summary attempts, one original-request main |

Each file event has a numeric `ts`, `agent=decepticon`, and a `payload.detail` for compaction. Neither failure stream nor failure file contains `compact.end`. The Rust unit tests also verify that main-model connection, authentication, and policy errors propagate without a retry. No external model or target was contacted.

The canonical Python `EngagementEvent` file schema contains `ts`, `type`, optional `agent`, and `payload`; it has no session field. Python's compaction proxy sets a telemetry session around the append, but `EventLog.append` does not serialize that value. The Rust file follows the actual on-disk schema.

The prebuilt Debian API image could not run the Ubuntu-built executable because its glibc is older, so this measurement uses the compiled executable and mount namespace, not a rebuilt final Docker image. It does not establish provider-backed CLI/TUI, OpenShell, checkpoint migration, or default Compose parity; those remain in [#1254](https://github.com/BitterSecurity/Decepticon/issues/1254). The default OSS Compose service remains Python.
