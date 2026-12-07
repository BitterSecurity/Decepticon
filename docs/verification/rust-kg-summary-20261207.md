# Rust KG summary verification — 2026-12-07

This unit ports the Python `kg_internal.summary.build_summary` read path into
the Quantum runtime. It is exported as `KgSummaryStore` and `KgSnapshot`, but
the production agent graph does not construct or inject it yet.

## Contract

`KgSummaryStore` reads a validated engagement partition through fixed,
parameterized Cypher. `KgSnapshot` owns parsed node and edge counts, the
revision token, up to five vulnerabilities, three unexplored entrypoints, and
ten crown jewels. Rendering is a pure function of that typed snapshot. It
omits empty sections and preserves the Python Markdown format.

The revision remains `rev-{engagement}-{max(node.lastupdated)}`. As in the
Python implementation, an edge-only write does not advance this token. A
future middleware must not infer that the token detects every edge change.
The vulnerability query deliberately takes the first 20 Neo4j rows without
ordering, then performs Python's stable severity ranking and keeps five. This
retains the existing behavior, including its unspecified choice when more
than 20 vulnerabilities exist.

All query predicates and relationship path checks bind the selected
engagement. The opt-in live test inserts same-partition and foreign nodes,
including foreign relationships that touch a selected-partition endpoint, and
asserts that counts, unexplored entrypoints, crown-jewel paths, revision and
rendered text exclude the foreign data.

## Verification

The first focused Cargo attempt stopped before the Decepticon crate compiled
because the shared `/dev/shm/decepticon-scanner-ranker-target` filled while
compiling public Quantum/OpenShell dependencies. No shared cache was deleted.
The accepted rerun used this worktree's ignored, on-disk Cargo target through
the shared build coordinator with two jobs, incremental compilation disabled,
and debug symbols disabled. C: free stayed around 10.21 GiB during the build.

| Check | Result |
| --- | --- |
| Focused Rust tests, final source | 2 passed; 1 opt-in live test ignored. |
| Live Neo4j focused test | 1 passed, 0 failed. |
| Full Rust library tests | 307 passed, 5 ignored, 0 failed. |
| Clippy `--lib --tests -- -D warnings` | Passed. |
| Rustfmt and `git diff --check` | Passed. |

The cached `neo4j:5.26.28-community` image ran in one disposable 2 GiB
container with loopback Bolt port 17689 and tmpfs `/data` (1 GiB) and `/logs`
(256 MiB). The live test confirmed an empty graph renders 0/0 and revision
zero; a null vulnerability label falls back to its key; foreign nodes and
cross-partition relationships do not enter counts, unexplored-entrypoint
classification, or viable paths. The container was stopped and removed after
the test. The opt-in test requires `DECEPTICON_KG_SUMMARY_LIVE_TEST=1`, an
exact loopback Bolt URI in `DECEPTICON_KG_SUMMARY_TEST_BOLT`, and
`DECEPTICON_KG_SUMMARY_TEST_PASSWORD` for a disposable Neo4j database.

## Remaining release work

Quantum KG state hydration, model-context insertion, tool registration, `kg_ingest`,
and CLI/TUI end-to-end flows remain separate. This module does not switch the
default Python service or qualify a v3.0.0 release by itself.

Graph labels and keys can contain target-controlled text. The current reader
renders them verbatim, and `UntrustedOutputMiddleware` does not guard content
inserted directly into a system message. Before agent wiring, the KG middleware
must treat the rendered summary as untrusted data and pass a malicious-label
test. The Python revision token also ignores edge-only writes; middleware
refresh must account for them separately.
