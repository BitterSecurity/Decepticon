# Rust OSINT knowledge-graph compatibility (2026-12-07)

Issue: [#1284](https://github.com/BitterSecurity/Decepticon/issues/1284). PR pending.

## Contract and implementation

The Python OSINT factory installs five `kg_*` tools in this order before `cve_lookup`: `kg_add_node`, `kg_add_edge`, `kg_query`, `kg_neighbors`, `kg_stats`. Their signatures, JSON-string response envelopes, canonical PascalCase node kinds and UPPER_CASE edge kinds are carried by the Rust Quantum role. The implementation uses the canonical allowlists already used by `kg_record`; a model-supplied kind cannot become arbitrary Cypher. The trusted Quantum state supplies the engagement through the existing `kg_candidate::engagement` validator. All graph matches on nodes and relationships include that engagement. An unavailable Neo4j connection returns `knowledge_graph_unavailable` with the Python workspace-file guidance, while the tools remain visible to the OSINT role.

Node IDs use the legacy first 16 SHA-1 hex digits of `kind::key`. Existing nodes without `_legacy_id` use the Python adapter's computed-ID fallback. Edges use the first 16 hex digits of `src->KIND->dst::` and MERGE with that key and engagement, matching the Python `Edge.make` plus KG shim path. Every Neo4j value is passed as a parameter; only kinds from the fixed allowlists are interpolated as labels or relationship types. Queries read the graph directly. This intentionally avoids the legacy Python `graph_transaction` side effect that resaved all graph content on a read.

## Verification record

- Source comparison: Python `tools/research/tools.py`, `_state.py`, `decepticon_core/types/kg.py`, `reporting/kg_adapter.py`; Rust `kg_record`, `kg_candidate`, `roles`.
- `cargo +1.100 fmt --all`: passed.
- `git diff --check`: passed.
- Focused Rust tests, full tests, Clippy, and ignored live two-engagement Neo4j test: **not run**. The shared machine C: free space was about 7.4 GiB when this source-only change was prepared, below the 10 GiB build admission threshold. These are mandatory before this PR can be marked ready for review.
- No Docker image, API, CLI or TUI turn was run for this change. This implementation does not switch the default Python service and does not claim product parity or a v3.0.0 release.

## Follow-up gates

After C: free space meets the build admission threshold, run focused `kg_compat` and OSINT role tests, then full runtime tests and Clippy under `/home/catow/.local/bin/with-build-slot`. Run the ignored live test against an isolated Neo4j database and inspect node, edge, severity-query, neighbor, and stats envelopes in two engagements. Re-test a real Quantum OSINT turn through the Rust API and CLI/TUI as part of the broader v3.0.0 parity gate. Record actual outputs and failures here before the PR is considered mergeable.
