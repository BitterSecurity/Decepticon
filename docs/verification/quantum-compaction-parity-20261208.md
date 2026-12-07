# Quantum compaction events, 2026-12-08

This verifies the Rust Quantum runtime against the public `quantum-agent-harness =0.0.3` package. `runtime/quantum-agent/Cargo.lock` records its crates.io checksum `431d7bd3143be983d9b5fb263a77f275ceb62994a9826c5e72de44081c5fc116`.

## Local checks

- `cargo +1.100 test --locked --lib run_controls::summarization::tests`: four tests passed. They cover no compaction, successful compaction, a failed summarizer with one original-request fallback, main-model connection/authentication/policy errors without retry, and concurrent runs.
- `cargo +1.100 test --locked --all-targets --quiet -- --test-threads=1`: 361 library tests passed, six ignored. The other binary and integration targets passed; one live-model test remained ignored because no provider credential was used.
- `cargo +1.100 clippy --locked --all-targets -- -D warnings`, Rustfmt, and `git diff --check`: passed.
- The CLI streaming package and CLI built with the repository's npm lockfile. CLI typecheck and the affected `runControls`, `RuntimeFooter`, `SessionFooter`, and `useAgent` tests passed, 81 tests across four files.

Cargo build, test, and Clippy commands and the two application builds used `/home/catow/.local/bin/with-build-slot`. The Cargo target was isolated to this worktree in RAM.

## API and terminal measurements

A local Rust HTTP responder returned OpenAI-compatible model responses. The locally built Quantum API registered 21 assistants and returned `/ok` HTTP 200. Stateless `POST /runs/stream` requests used `stream_mode=["custom","values"]`.

| Input | HTTP | Custom event order | Result |
| --- | --- | --- | --- |
| Short user message | 200 | `runtime_status`, `compact.start`, `compact.end` | `mock answer` |
| Long history with `run_controls.autocompact=1024` | 200 | `runtime_status`, `compact.start`, `compact.end` | Two model calls, then `mock answer` |
| Same long history, summarizer HTTP 500 | 200 | `runtime_status`, `compact.start`, `summarization_skipped` | Nine summary attempts, then one original-request model call and `mock answer` |

The failure stream had no `compact.end`. The Rust tests also prove that errors from the main model propagate without an original-request retry.

The built CLI connected to this API in a disposable engagement workspace with a local `example.invalid` scope. In both inline mode and a 120-column full-screen terminal, it displayed `mock answer` and `Compact auto · checked` after the short run. The first mock responder returned a non-streaming JSON response to a streaming model call, which produced an empty AI message; after the responder returned OpenAI chunk events, the same CLI flow displayed the answer. No real target was contacted.

This is a local mock-model and terminal check. It does not measure a live provider, OpenShell admission, persisted checkpoint migration, the Docker image, or every CLI/TUI interaction. Python also appends compaction events to `events.jsonl`; this Rust change emits custom stream events but does not add those log records. [Issue #1305](https://github.com/BitterSecurity/Decepticon/issues/1305) tracks that remaining parity gap. The default OSS Compose service remains Python.
