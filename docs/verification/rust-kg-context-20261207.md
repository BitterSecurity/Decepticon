# Rust KG context verification — 2026-12-07

This unit ports the KG state and model-context lifecycle from Python
`KGMiddleware` to a standalone Quantum `KgContextMiddleware`. The production
agent does not register it or expose KG write tools yet.

## Contract

The middleware reads one engagement through `KgSummaryStore`. It uses
`engagement_name` as the read scope, which the launcher binding validates when
active. It derives `kg_engagement` from that name and writes `kg_revision`
and `kg_summary` into Quantum state. The `kg_engagement` channel remains owned
by `EngagementContextMiddleware`. The summary is
rebuilt when the revision changes, the state is missing, or a KG write tool
marks the revision dirty. A failed read clears cached summary state so the
model does not see stale graph data as current.

An independent review found that a caller could submit
`engagement_name=A, kg_engagement=B` and read B's summary. The reader now uses
only `engagement_name`; a run with only `kg_engagement` cannot read the graph.
The shared `kg_add_candidate`/`kg_record` scope helper rejects mismatched
labels before a write, and the launcher binding rejects a foreign
`kg_engagement` in state or run context. Standalone writer tests without a
launcher binding can still supply `kg_engagement` alone.

The Python middleware puts graph labels and keys in the system message. This
Rust unit changes that trust boundary. It adds a static instruction to the
system message, then prepends a bounded synthetic user message containing the
graph summary as marked untrusted data. It neutralizes closing KG markers and
special chat tokens. The synthetic message is used only for a model call and
does not add a conversation message to checkpoint state.

## Verification

The tests ran in this worktree through `/home/catow/.local/bin/with-build-slot`
with two Cargo jobs, no incremental compilation, no debug symbols, and an
ignored local disk target. C: had about 19.49 GiB free at the live test and
did not materially change during these checks.

| Check | Result |
| --- | --- |
| Focused Rust `kg_context::tests` | 7 passed, 1 opt-in live test ignored. |
| Quantum graph after-model write call | The test-only `kg_record` call left `kg_revision=dirty` after the model and tool steps. |
| Model-context trust boundary | A forged input `kg_summary`/`kg_revision` did not replace the store summary; malicious closing markers and chat tokens stayed out of system instructions. |
| Cross-engagement regression | Quantum graph input with `engagement_name=A, kg_engagement=B` read only A; no name with only `kg_engagement=B` performed no KG read. Both writer tools rejected A/B scope mismatch before store writes. |
| Cached Neo4j 5.26.28 live graph | 1 passed on the scope-fix source, 0 failed. The selected engagement had one node, zero scoped edges, and revision 42; a foreign node and relationship stayed out of the summary and model input. |
| Full Rust library | 317 passed, 6 ignored, 0 failed. |
| Clippy `--lib --tests -- -D warnings` | Passed after a test lock-scope fix. |
| Rustfmt and `git diff --check` | Passed. |

The live test used a cached `neo4j:5.26.28-community` image with a disposable
2 GiB container, loopback Bolt port 17691 for the scope-fix run, tmpfs `/data` (1 GiB), and tmpfs
`/logs` (256 MiB). The container was stopped and removed. Run this opt-in test
only against a disposable loopback database with
`DECEPTICON_KG_CONTEXT_LIVE_TEST=1`, `DECEPTICON_KG_CONTEXT_TEST_BOLT`, and
`DECEPTICON_KG_CONTEXT_TEST_PASSWORD`.

## Remaining release work

The KG middleware is exported but unregistered. `kg_record`, `kg_ingest`, and
the plugin specialist graphs still need production wiring. The static policy
does not claim a KG tool exists unless it is in the model's tool list. Real
model behavior and CLI/TUI parity remain unmeasured. This unit does not change
the default Python service or qualify the v3.0.0 release.

The inherited revision token watches node timestamps. The middleware marks
the revision dirty after a KG write tool call, then rebuilds the summary on
the next agent invocation even if only a relationship changed. External graph
writes without a KG tool call are not detected until a node timestamp changes.
