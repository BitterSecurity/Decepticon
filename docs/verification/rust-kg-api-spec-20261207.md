# Rust KG API document parser verification — 2026-12-07

## Scope

`research::kg_ingest::parse_api_spec` converts caller-supplied OpenAPI JSON/YAML
or Postman collection bytes into the `Entrypoint` and `SourceFile` observations
used by the existing `kg_record` writer. It accepts the source path only for
format selection and the filename label. It does not open that path, resolve
`$ref`, contact an API target, write Neo4j, or register a Quantum tool.

The port retains the Python adapter's first OpenAPI server URL, method filter,
source SHA-256 prefix, nested Postman item order, raw Postman URL, operation
keys, `CONTAINS` edges, empty-result summary, and external `$ref` rejection.
OpenAPI route and method iteration preserve source order without enabling
`serde_json`'s global `preserve_order` feature. The `requires_roe` observation
property is legacy data parity; this parser does not enforce target policy.
Postman routes use Python-compatible URL preprocessing and final-segment
parameter handling; external `$ref` detection follows the same leading-control
and embedded-tab/newline cleanup used by Python `urlparse`.

## Measured local checks

From `origin/main` `17c01ac026f13abdb099b997f6e505ea6000c52a` with Rust
1.100, locked public dependencies, a task-owned Cargo target, two jobs,
incremental compilation disabled, and the shared build coordinator:

| Check | Result |
| --- | --- |
| `cargo test --locked --lib research::kg_ingest::api_spec_tests` | 9 passed. The first run exposed and reproduced a missing Postman `request` map panic (5 passed, 1 failed), then passed after the fix. Two URL parity regressions failed before their fix (7 passed, 2 failed), then all 9 passed. A further local-reference case failed before the netloc correction and passed afterward. |
| `cargo test --locked --lib` | 339 passed, 6 opt-in tests ignored. |
| `cargo check --locked --lib` | Passed. |
| `cargo clippy --locked --lib -- -D warnings` | Passed. |
| `cargo fmt --all -- --check` and `git diff --check` | Passed. |

The Rust tests cover JSON and YAML OpenAPI order, byte hash and edge keys,
Postman nested item order and structured URLs, relative URL queries and
fragments, semicolon parameters, internal versus external references with
control characters, unsupported and empty documents, invalid input, and a dotfile
whose name is `.yaml` but whose Python `Path.suffix` is empty.

## Remaining integration

No live Neo4j or API-target request was performed: the new function has no
I/O or writer integration. A future `kg_ingest` tool must read the artifact
through the authorized OpenShell workspace backend, bind the trusted
engagement, record observations atomically, and append the writer's real
`records` counts. The default Python CLI/TUI and service remain unchanged.
