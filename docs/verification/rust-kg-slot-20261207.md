# Rust KG slot integration — 2026-12-07

## Scope

The Quantum API server now creates an optional KG service bundle when any
`DECEPTICON_NEO4J_*` setting is present. It initializes the canonical Neo4j
writer schema and the summary reader before constructing role graphs. Missing
required credentials or a failed Neo4j connection fail server startup visibly.
An empty `DECEPTICON_NEO4J_DATABASE` selects the `neo4j` default. With no KG
settings, the existing role graphs compile without KG tools or context.

The standard role contract gives the `kg` slot to `analyst`,
`contract_auditor`, and `ad_operator`. Those roles receive the existing
`KgContextMiddleware` in contract order and the `kg_record` tool with a role
name supplied by the server. The tool derives engagement scope from trusted
run state. Other standard roles and planning/plugin graphs do not receive it.
The server does not expose `kg_ingest` or activate the six plugin graphs.

## Verification

Tests used Rust 1.100, locked public registry dependencies, an isolated
on-disk Cargo target, two Cargo jobs and the shared build coordinator.
Windows C: was approximately 19.8 GiB free during the original checks and
16.5 GiB during the latest post-merge checks. The latest checks used `main` at
`fabb41931e6eb6abffed58c717ae97c53029b6d7`, including the merged Rust
scanner-output parsers, API document parser and unregistered ingest tool from
PRs #1280–#1282.

| Check | Result |
| --- | --- |
| Standard role slot test | 1 passed; exactly Analyst, Contract Auditor and AD Operator receive `kg`. |
| Live Quantum graph with Neo4j 5.26.28 | 1 passed. Analyst called real `kg_record`, created one Host scoped to engagement A, kept engagement B empty, and persisted trusted `created_by=analyst` and `source_episode_id=kg-live-1`. The next graph invocation exposed the refreshed one-node summary to the model. |
| Local server without Neo4j settings | `/ok` returned HTTP 200 and `/assistants/search` returned HTTP 200 with the default in-memory API store. |
| Local server with Neo4j 5.26.28 | `/ok` returned HTTP 200 and `/assistants/search` returned HTTP 200 with 21 assistants, including Analyst, Contract Auditor and AD Operator. The disposable Bolt container was stopped after the probe. |
| Analyst HTTP API run with Neo4j 5.26.28 and a local mock OpenAI model | `/runs/wait` returned HTTP 200 with four messages, including a `kg_record` tool result. The mock saw `kg_record` in both model requests. Neo4j returned one Host with `engagement=kg-api-a`, `created_by=analyst`, and `source_episode_id=kg-api-1`. The disposable model and Bolt servers were stopped after the probe. |
| Partial Neo4j settings | A server with only `DECEPTICON_NEO4J_URI` exited 1 and reported `missing required DECEPTICON_NEO4J_USER`. |
| Full `cargo test --locked --all-targets` | Passed again after merging `main`: 351 library, 2 reference binary, 1 server binary, 4 time-window binary and 1 operator API test passed; 8 opt-in tests ignored. |
| `cargo check --locked --all-targets` and `cargo clippy --locked --all-targets -- -D warnings` | Passed again after merging `main`. |
| Rustfmt and `git diff --check` | Passed again after merging `main`. |

The live test used the cached `neo4j:5.26.28-community` image in a disposable
loopback-only container on Bolt port 17692, with tmpfs data/logs and a 2 GiB
memory limit. It ran with `DECEPTICON_KG_SLOT_LIVE_TEST=1` and the three
`DECEPTICON_NEO4J_*` connection values. The test is ignored in normal runs;
it must target a disposable loopback database.

The full Docker image build remains a required integration gate before a PR
can be called ready. It was not started because Windows C: was below the
25 GiB admission threshold. The parent migration task owns the image and
end-to-end API gate after this source unit is integrated.

## Compatibility limits

This wires the Rust Quantum API graph only. The current default Python
LangGraph service and CLI/TUI path are not switched by this unit. The Rust KG
tool surface is narrower than the Python middleware because `kg_ingest` and
plugin-specific graph tools are still pending. This unit does not establish
v3.0.0 CLI/TUI parity or qualify a release.
