# Quantum invocation Unit 8 grounding

Base: `origin/main@8288852eccf66c452fcf8a6d42bcc7d042b25ce4`

## Product boundary

Unit 8 must run a real compiled Quantum Agent graph through the durable run and saver authorities
already merged in Units 6 and 7. It must translate a bounded, non-secret subset of Quantum stream
events into the durable run ledger and leave an exact terminal or resumable state. It is not a
desktop-only adapter and must be reusable by the later CLI, TUI, MCP, skills and Tauri clients.

This unit does not yet build every Decepticon tool graph, expose the final client route, or switch
the default Compose path. Those callers must consume the one invocation contract produced here.

## Current authoritative invariants

- One `AttemptClaim` becomes one caller-owned `PendingQuantumDispatch`. A dispatch commit whose
  acknowledgement is lost is resolved under `BEGIN IMMEDIATE`. Callers never guess whether it ran.
- One `DispatchedAttempt` can activate one `PreparedQuantumSaver` exactly once. The resulting
  `ActiveQuantumSaver` is deliberately non-cloneable and does not expose its official saver outside
  the work-store module.
- The official SQLite saver writes to the protected WorkStore database. A scoped proxy permits only
  the selected resume closure and outputs owned by the active attempt. Quiescent attestation seals
  the selected frontier plus ancestor closure and returns the exact dispatch authority.
- `PendingQuantumAttestation` is caller-owned across commit cancellation and can resolve exact
  absent, committed, partial and conflicting states. Its receipt is the only resumable checkpoint
  authority.
- A run has at most one active attempt. Its event ledger has sequences 1 through 4096. Ordinary
  events end at 4094 and the last two slots are reserved for budget/cancellation closure.
- `append_quantum_observation` currently consumes `DispatchedAttempt` by value. If its SQLite commit
  succeeds but the acknowledgement future is cancelled, the caller loses the only authority and
  cannot distinguish the committed revision from the prior revision. Unit 8 must not build a real
  invocation on this gap.
- Quantum Agent `pregel::invoke` accepts a compiled `Graph`, `Saver`, thread ID, `Input`, `RunOpts`
  and a synchronous `FnMut(Event)` sink. It observes `RunControl`, flushes submitted saver work before
  returning, and reports interrupts through stream events/checkpoints. The sink cannot await SQL.
- The active saver already records the latest committed output per checkpoint namespace internally,
  but no production API derives the final composite selection for attestation. The caller must not
  guess this from an unrelated event payload.
- Tool stream values can contain arguments, output, credentials and target data. Durable projection
  may retain bounded tool identity/lifecycle and user-visible assistant text, but must not persist
  raw tool input, output or token chunks by default.
- Dropping an HTTP or desktop request must not silently abort the sole graph owner and lose its
  linear authorities. Explicit cancellation and process-restart recovery must have distinct,
  verifiable outcomes.

## Relevant old Drafts

- #1422 used a bounded channel and one SQL writer, which is directionally useful, but it targeted an
  obsolete `ClaimedWorkRun` schema. Its append consumed authority without ambiguous-commit recovery,
  its invocation marker duplicated current run ownership and it never compiled or ran under its
  recorded resource gate.
- #1427 assembled a work graph and introduced runtime-only observation policy. It was stacked on
  obsolete graph/tool branches, did not claim or invoke a run and never completed focused Cargo or
  native OpenShell/model verification. Its role-factory and observation-policy ideas are design
  inputs, not mergeable authority.
- #1429 wrapped the old claim, input, graph, checkpoint and invocation flow. It had no current
  `QuantumRun` ledger, durable dispatch resolver or official saver attestation. Its Drop path spawned
  a best-effort generic attention update rather than retaining exact invocation authority.
- #1424's atomic terminal intent is still required, but its old schema and unexecuted tests are not
  evidence for the current ledger.

## Arena artifact

Each candidate produces a concrete Unit 8 design with:

1. Public and crate-private Rust types and method signatures.
2. The unique owner of dispatch, observation, saver and attestation authority at every state.
3. Exact ordering for start/retry/resume, graph dispatch, observation drain, checkpoint selection,
   attestation and terminal transition.
4. Explicit behavior for queue saturation, event persistence failure, graph error, interrupt,
   operator cancellation, future cancellation and process restart.
5. Schema/migration changes needed for idempotent observation commit resolution.
6. RED-first tests and Linux/native-Windows qualification boundaries.

## Rubric

1. **Linear authority:** no cancellation or commit acknowledgement loss can duplicate invocation or
   lose the only recovery authority.
2. **Saver correctness:** the graph can run only through the active official saver and attestation
   derives the exact root/subgraph frontier from saver-owned state.
3. **Observation safety:** order, bounded backpressure and idempotency are explicit. Raw tool input,
   output and secrets never enter the durable projection by default.
4. **Lifecycle completeness:** completed, paused, failed, cancelled, outcome-unknown and restart
   states are each reachable only through a typed, testable transition.
5. **Shared product contract:** later CLI/TUI/MCP/Desktop callers need one small API and cannot
   construct a parallel runtime or bypass the durable ledger.
6. **Proof quality:** migration, concurrency, cancellation, restart and real graph+saver behavior
   have executable RED/GREEN tests on Linux and the required native Windows boundary.

## Rejected shortcuts

- Collecting events only in memory and writing them after invocation: loses ordered progress and
  makes crash recovery lie.
- Blocking the synchronous Quantum event callback on async SQLite: risks runtime re-entry/deadlock
  and couples graph scheduling to storage latency.
- Reusing #1422/#1429 unchanged: preserves an obsolete second ownership model.
- Exposing or cloning the raw saver so a caller can invoke directly: bypasses the activation and
  attestation authority established by Unit 7.
- Treating request-future cancellation as a graph failure: a dropped client is not proof that the
  graph stopped or that its final SQLite commit did not land.
