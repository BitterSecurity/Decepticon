# Rust `kg_record` verification — 2026-12-07

This record covers the proposed Quantum Harness `kg_record` tool. It is
exported but not registered in a production graph or release image.

## Contract

The tool accepts the Python-compatible JSON list **string** of observations.
It validates the complete batch before opening a transaction, filters
non-object entries, groups valid node labels and edge types, flattens nested
properties to JSON text, and returns a JSON string with `created`, `merged`,
`edges`, and `revision` or `{ "error": ... }`. An empty list reads the current
engagement revision without writing. The engagement comes from Quantum state;
the host supplies the trusted role, and the Quantum tool-call ID supplies
`source_episode_id`. None of these are model arguments. The tool result is
wrapped as untrusted output because errors can echo model-provided labels.

One explicit Neo4j transaction writes all grouped nodes before edges. Both
edge endpoints and the relationship carry the same engagement. A write error
rolls back the transaction; a transient deadlock is retried after rollback
with bounded backoff. Node IDs use the legacy SHA1 `kind::key` derivation.
Agent properties cannot replace engagement, timestamps, creator, episode,
node key, legacy ID or the internal create-count marker; edge properties
cannot replace engagement, provenance or weight. The `key`, `_legacy_id` and
`_jc` exclusions harden the Python behavior so model data cannot alter dedup
identity or created/merged counts.

The store installs only the 52 fixed data-label constraints shipped in the
Python V001–V004 schema, before exposing the tool. It accepts only those
labels and the 102 shipped `EdgeKind` relationship types. The fixed sets were
compared programmatically with the Python migration and enum sources with no
differences. Custom plugin node and edge kinds require host schema/allowlist
registration. This differs from Python's unconstrained custom-kind path and
prevents an agent from creating unbounded graph tokens or schema objects.
`MigrationLog` is intentionally excluded from agent-writable labels.

## Local checks

The existing `/dev/shm/decepticon-scanner-ranker-target` and shared build
coordinator were used while C: free was above the focused 10 GiB threshold.

| Check | Result |
| --- | --- |
| `cargo +1.100 fmt --all -- --check`; `git diff --check` | Passed. |
| `cargo +1.100 check --lib` | Passed; refreshed `Cargo.lock` for the existing `neo4rs` 0.8.0 `json` feature. |
| `cargo +1.100 test --locked --lib research::kg_record::tests` | Final source: 4 passed, 1 intentionally ignored live test. Includes a real Quantum graph tool call and output wrapper. |
| `cargo +1.100 test --locked --lib` | Final source: 305 passed, 4 ignored, 0 failed. |
| `cargo +1.100 clippy --locked --lib --tests -- -D warnings` | Final source: passed. |

## Live Neo4j measurement

An isolated cached `neo4j:5.26.28-community` container used loopback Bolt
port 17688, 2 GiB memory limit, and disposable tmpfs data/logs. The opt-in
test requires `DECEPTICON_KG_RECORD_LIVE_TEST=1` and an exact loopback Bolt
URI. It passed three times: on a fresh database, on the same database with
existing Rust constraints, and on a fresh database after applying the Python
V001 migration. The last run confirmed the original `host_key_engagement`
constraint and new fixed AD/Technology constraints coexist.

The live test measured a two-node and one-edge batch, a same-key merge, no
cross-engagement link to a foreign-only endpoint, and a forced later-node
property failure that left the earlier valid node absent after rollback. Eight
concurrent writes to one Host key left one node. Those three runs preceded
the fixed edge-kind list. The final source passed a fourth fresh-database
run using shipped `HOSTS` and the same assertions. All test nodes were removed;
the scoped leftover count was zero, and all temporary containers were
removed. A 256 MiB tmpfs failed Neo4j transaction-log preallocation before
readiness; the successful runs used 1 GiB tmpfs for `/data`.

## Remaining release work

The Python KG summary/revision middleware, `kg_ingest`, plugin graph
registration, and CLI/TUI flow are not included. The Rust candidate tool still
has its separate Neo4j store. No release Docker image or real-model flow was
built or measured in this change; C: free remained below the 25 GiB full-build
admission. This change alone does not qualify v3.0.0.
