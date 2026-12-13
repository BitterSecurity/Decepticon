# Rust OSINT knowledge-graph compatibility (2026-12-07)

Issue: [#1284](https://github.com/BitterSecurity/Decepticon/issues/1284). Draft PR: [#1285](https://github.com/BitterSecurity/Decepticon/pull/1285).

## Contract and implementation

The Python OSINT factory installs five `kg_*` tools in this order before `cve_lookup`: `kg_add_node`, `kg_add_edge`, `kg_query`, `kg_neighbors`, `kg_stats`. Their signatures, JSON-string response envelopes, canonical PascalCase node kinds and UPPER_CASE edge kinds are carried by the Rust Quantum role. The implementation uses the canonical allowlists already used by `kg_record`; a model-supplied kind cannot become arbitrary Cypher. The trusted Quantum state supplies the engagement through the existing `kg_candidate::engagement` validator. All graph matches on nodes and relationships include that engagement. An unavailable Neo4j connection returns `knowledge_graph_unavailable` with the Python workspace-file guidance, while the tools remain visible to the OSINT role.

Node IDs use the legacy first 16 SHA-1 hex digits of `kind::key`. Existing nodes without `_legacy_id` use the Python adapter's computed-ID fallback. Edges use the first 16 hex digits of `src->KIND->dst::` and MERGE with that key and engagement, matching the Python `Edge.make` plus KG shim path. Every Neo4j value is passed as a parameter; only kinds from the fixed allowlists are interpolated as labels or relationship types. Queries read the graph directly. This intentionally avoids the legacy Python `graph_transaction` side effect that resaved all graph content on a read.

Independent source review found observable edge cases. The Rust parser now separates Python's legacy ID key from its persisted key when `props.key` is falsy, rejects an empty persisted key, and renders array/object keys with Python-style spacing, quoting, and insertion order. The `serde_json` `preserve_order` feature is enabled for this crate so that composite keys retain input object order; this feature also changes JSON object iteration order elsewhere in the runtime. The Rust tool also reproduces the Python adapter's `0.0`-to-`1.0` weight readback and the immediate input-label response even if `props.label` later overrides the stored value. It serializes the five compatibility tools within this Rust process so a tool response's counts cannot interleave with another compatibility-tool write. Other KG writers and external Neo4j clients do not share this process lock. Python's `direction="both"` neighbor order depends on the order Neo4j returns edges without an `ORDER BY`; exact array order across implementations is not guaranteed. Python may briefly report two in-memory nodes after a falsy-key write followed by a default-key write, even though both merge to one stored Neo4j node. Rust reports the stored count directly. Composite keys containing control characters or floating-point exponent notation may still yield a different Python string representation; ordinary deterministic string keys avoid this case.

## Verification record

- Source comparison: Python `tools/research/tools.py`, `_state.py`, `decepticon_core/types/kg.py`, `reporting/kg_adapter.py`; Rust `kg_record`, `kg_candidate`, `roles`.
- `cargo +1.100 fmt --all -- --check` from `runtime/quantum-agent`: passed after the review fixes.
- `git diff --check`: passed.
- Independent source review: no cross-engagement read or Cypher identifier injection found; three edge cases above were identified and corrected. The revised source has not yet received a second independent verdict.
- Focused Rust tests, full tests, Clippy, and ignored live two-engagement Neo4j test: **not run**. The shared machine C: free space was about 7.4 GiB when this source-only change was prepared, below the 10 GiB build admission threshold. These are mandatory before this PR can be marked ready for review.
- No Docker image, API, CLI or TUI turn was run for this change. This implementation does not switch the default Python service and does not claim product parity or a v3.0.0 release.

## Follow-up gates

After C: free space meets the build admission threshold, run focused `kg_compat` and OSINT role tests, then full runtime tests and Clippy under `/home/catow/.local/bin/with-build-slot`. Run the ignored live test against an isolated Neo4j database and inspect node, edge, severity-query, neighbor, and stats envelopes in two engagements. Re-test a real Quantum OSINT turn through the Rust API and CLI/TUI as part of the broader v3.0.0 parity gate. Record actual outputs and failures here before the PR is considered mergeable.

## Latest main source integration (2026-12-08)

A clean verification worktree merged PR #1285 with remote main
`75e3f1ddf7b928fa3d05ddd511999d7600badfc8` without force push. Only
`CHAGELOG.md` conflicted; both proposed entries and the newer merged history
were retained. Current-source Rustfmt, locked Cargo metadata without builds,
and `git diff --check` passed. This does not execute the KG tools.

Windows C: free space was 5,261,754,368 bytes after those checks, below the
user-set 5 GiB build admission. Current-head Cargo tests/Clippy, live
Neo4j isolation, final image, and CLI/TUI behavior remain unmeasured.

## Current main source integration (2026-12-13)

Merged main `2248489db3db1be6f77829a77600186c860e3000` into the clean
task branch without rewriting history. The only conflict was the changelog;
both unique #1285 entries and the newer main history were kept. Rustfmt and
diff checks pass on the combined source. The previous current-head run on
`4a324ad0` passed five focused `kg_compat` tests with one intentionally
ignored live test, the serial all-targets suite and all-targets Clippy with
`-D warnings`. These results predate this merge. The disposable Neo4j live
attempt failed before testing the contract because its first `/data` tmpfs
was too small; a larger disposable database reached an online state, but the
shared coordinator refused the queued Rust run below the 5 GiB Windows C:
admission. A qualified live isolation result and current-source Cargo run
remain required before this PR is ready.

Main `3cc03b13aa70fd25ab4ebbc6839b9769550558cb` (OpsControl) was
subsequently merged into this branch without changing the OSINT tool code.
The live Neo4j test now includes a high-severity query for each of two
engagements, with a low-severity left-side control. That extension has not
yet run against Neo4j. Current-head Rust and real API verification remain
required before the draft can be marked ready.

## Live Neo4j isolation on the current stacked source (2026-12-13)

The ignored Rust test
`research::kg_compat::live_tests::two_engagements_cannot_read_or_link_each_others_ids`
passed 1/1 in 11.54 seconds on branch head `c15cfbce` through the shared
build slot. It connected to an isolated Neo4j 5.26.28 container through
loopback Bolt port 17692 with a 2 GiB tmpfs data directory. The test created
two engagement namespaces, rejected a cross-engagement edge and foreign-node
lookup, kept local edge IDs idempotent, and returned separate node/edge
statistics. Its newly added cases also filtered high and critical
Vulnerability nodes per engagement while excluding the left low-severity
control. The disposable database contains synthetic fixture data only and
will be removed after the remaining KG tests. Full current-head Rust checks,
current image/API behavior and CLI/TUI parity are still required.

The locked serial all-targets runtime suite passed on source `c742bd2d`
through the shared build slot. It covered 403 library cases (393 passed,
10 intentionally ignored), six checkpoint-audit tests, two reference
hydration tests, four time-window tests, two operator-API tests, and the
server and partial-Neo4j startup targets. The live isolation test above
ran on `c15cfbce`; `c742bd2d` changed only this verification record.
All-targets Clippy with `-D warnings` also passed on the same source in
33.99 seconds. The current-source image/API turn followed below.

The current-source Docker release image built through the shared slot from
`e291b7ff`. Its image ID is
`sha256:53d4db5790c8396c7f3541e80d74d6f1319fe9748df027789150f877479e398c`,
inspect size 57,428,435 bytes, and default user `decepticon` (UID 10001).
An isolated container used the local loopback Neo4j and an HTTP model test
fixture through the production OpenAI-compatible model route. `/ok` returned
HTTP 200; `/assistants/search` returned 21 registered assistants. Stateless
`/runs/wait` returned HTTP 200 for both `osint_operator` and `exploit`.
The model endpoint captured 15 OSINT tool definitions, including
`kg_add_node`, `kg_add_edge`, `kg_query`, `kg_neighbors`, `kg_stats` in that
order before `cve_lookup`. It captured 11 Exploit definitions and no KG
compatibility tool. The model returned a benign text answer in both runs.
This measures image startup, registration, role-visible tool contracts and
model transport; the live Neo4j test above separately measures tool execution
and engagement isolation. No CLI/TUI run or real provider turn was performed
for this PR; those remain part of the v3.0.0 product parity gate.

A further image run made the mock model request `kg_stats` through the real
`osint_operator` Quantum graph. With no `kg_engagement` state, the API
returned `kg_engagement is not set on agent state`. Supplying a synthetic
engagement in the API input returned HTTP 200 with four messages: human,
assistant tool call, `kg_stats` tool result, and final assistant. The tool
result reported `nodes: 0`, `edges: 0`, and `backend: neo4j` inside the
runtime's untrusted-output wrapper. The model endpoint received a second
completion request containing the tool result. This exercises the new tool
through the Quantum graph and live database without a target scan.

## Browser stack source verification

An earlier #1286 combined source (`63171564`) passed five focused OSINT KG
tests, the serial Rust library suite with 378 passing tests and seven
environment-dependent ignores, and library/binary Clippy with `-D warnings`.
Those results predate this latest main integration. The browser bridge's
current-source test and admitted flow are tracked in its own verification
record.
