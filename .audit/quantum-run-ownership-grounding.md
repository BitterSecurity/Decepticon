# Quantum run ownership Unit 6 grounding

## Goal

Make the admitted exact Work runtime the durable owner of one Quantum run without creating a second execution-intent model. The result must be a current-main foundation for actual graph invocation, checkpoint resume, bounded event observation, and client start/status APIs.

This unit must move the product toward a Rust and Quantum-only runtime. It must not preserve Python/LangGraph as an execution fallback.

## Current authoritative state

- Base is `origin/main@6d251a58dff945d44e1ca593f5671dd3654065ea`.
- WorkStore schema v7 owns one immutable `ExecutionIntent` per Work and one immutable admitted `SandboxBinding` per intent.
- The binding contains the exact `binding_digest` and OpenShell `runtime_generation`.
- `WorkRuntimeRegistry` owns process-local attachment by `(work_id, intent_id, binding_digest, runtime_generation)` and rechecks the protected authorization and live OpenShell identity.
- `work_server` holds an exclusive `WorkServerLease` for one WorkStore home, but concurrent requests inside that process still need durable arbitration.
- No current-main WorkStore table owns Quantum run identity, attempts, events, or checkpoint state.
- Current main has Quantum graph construction and harness invocation APIs. The product Work service does not invoke a graph.
- The runtime depends on `quantum-agent-harness = 0.0.3`. It has the Postgres checkpoint feature through `quantum-agent-api`, but no compiled SQLite saver dependency.
- Draft PRs #1418, #1421, #1422, #1427, and #1429 were never compiled and are based on an obsolete separate `WorkRunIntent` stack. Their behavioral intent is input, not mergeable code.

## Required invariants

1. Existing `ExecutionIntent` and `SandboxBinding` remain the admission authority. A new run cannot restate or weaken them.
2. One exact admitted binding has one durable logical Quantum run identity.
3. At most one active invocation attempt exists for that run, including concurrent HTTP requests.
4. A process crash leaves a durable, classifiable state. Restart reconciliation must not silently start a second invocation.
5. Retry and resume are distinct operations. A retry cannot accidentally replay model or tool effects.
6. Checkpoint identity is stable across process attempts for the same logical run and cannot cross Work, intent, binding, or runtime generation.
7. Observations are append-only, bounded, ordered, and scoped to the exact run. Event persistence failure must fail closed before reporting success.
8. Durable state has one owner in WorkStore. Process-local task handles and cancellation controls have one owner in the runtime registry.
9. External JSON and database rows are parsed into typed Rust states. Invalid state combinations fail closed.
10. The first implementation slice must be verifiable without a real model. It must prove CAS ownership, crash classification, and exact identity through observable behavior.

## Candidate artifact

Each candidate writes a concrete architecture with:

- Rust types and public signatures.
- SQLite tables, constraints, indexes, and migration behavior from schema v7.
- The state machine and legal transitions.
- Ownership split between WorkStore, WorkRuntimeRegistry, and the future graph invoker.
- Crash, cancellation, concurrent start, retry, and resume behavior.
- How checkpoint and event modules attach without adding a second run owner.
- The smallest first PR and its RED tests.
- Rejected alternatives and reasons.

Do not write production code.

## Fixed rubric

Score each item from 0 to 5.

1. Single ownership. There is one durable authority and one process-local execution owner with no duplicated intent model.
2. Crash and concurrency correctness. The design prevents double invocation and classifies every crash boundary with an idempotent recovery path.
3. Resume-ready identity. Checkpoint and event identities remain exact and stable without forcing an unverified SQLite dependency into the first slice.
4. Small verifiable delivery. The first PR is narrow, has observable RED tests, and does not claim graph execution before it exists.
5. Extensibility with low caller knowledge. HTTP, desktop, TUI, and future graph code use one typed boundary and do not coordinate raw rows or tokens themselves.
6. Migration and audit quality. Schema v7 upgrades safely, state history is inspectable, and corrupt or ambiguous rows fail closed.

