# Quantum run ownership arena cross-judge

## Verdict

Recommend **Candidate A as the base**, after correcting its checkpoint address
and pre-dispatch preparation order. Do not merge the two state machines.
Candidate A is the safer durable authority because it pins the graph identity
and revision and gives the event ledger a finite, fail-closed lifetime. Those
properties are required for an exact resume after a product upgrade and for the
grounding's bounded-observation invariant. Candidate B has the cleaner
checkpoint address and local-preparation order, but its run row has no graph
pin and its event table is deliberately unbounded until a later decision.

The margin is narrow because A is not implementable verbatim: its run row
stores only `latest_checkpoint_id` even though checkpoint identity is
`(run_id, checkpoint_namespace, checkpoint_id)`. That must be fixed before the
schema is committed. With that correction, A has the stronger safety core.

## Fixed-rubric scores

| Fixed rubric item | A | B | Cross-judge reason |
| --- | ---: | ---: | --- |
| 1. Single ownership | 5/5 | 5/5 | Both retain `ExecutionIntent` and `SandboxBinding` as admission authority, put durable run/attempt history in WorkStore, and leave only live task/cancel handles in the existing runtime registry. Neither adds `WorkRunIntent`. |
| 2. Crash and concurrency correctness | 5/5 | 5/5 | Both use a partial unique active-attempt index, private capability digest plus CAS, a durable marker before `invoke`, conservative post-marker ambiguity, and pre-listener idempotent recovery with no automatic invocation. |
| 3. Resume-ready identity | 4/5 | 3/5 | A has a stable server-generated thread, attempt-specific Quantum run ID, exact attachment intent, and a graph revision pin, but its latest-checkpoint pointer drops namespace. B has the better composite checkpoint pointer and stable logical thread, but no graph ID/revision pin, so an upgraded binary can resume the same lineage with different graph code. |
| 4. Small verifiable delivery | 4/5 | 4/5 | Both stop before HTTP, model calls, graph invocation, and an unqualified saver, and both propose observable concurrency/reopen/process RED tests. Four tables plus exact triggers and recovery are still a substantial first PR, so neither earns 5. |
| 5. Extensibility with low caller knowledge | 4/5 | 5/5 | A's later service contract is typed and server-owned, but its store boundary splits `ensure(authorization, graph pin)` from `claim(run_id, ...)`, requiring more coordinator knowledge. B's Work/intent-scoped claim and Work/intent-scoped future routes hide run/binding/thread identity more completely. B still needs an internal live-authorization check before claim. |
| 6. Migration and audit quality | 4/5 | 3/5 | A pins graph revision, uses an allowlisted event kind, reserves a terminal event slot, hashes payloads, and specifies exact schema/corruption checks; the incomplete checkpoint pointer prevents 5. B has good composite FKs and event-tail verification, but no total event cap, no graph pin, and a regex-only event kind despite claiming typed state. |
| **Total** | **26/30** | **25/30** | **A wins on the two invariants that cannot safely be postponed: executable graph identity and finite audit growth.** |

## Current-source confirmation

- Current `WorkStore` is schema v7, uses the existing exact verifier and a
  one-connection SQLite pool. Adding v8 through the existing
  `BEGIN IMMEDIATE` migration and exact SQL verification is grounded.
- `BoundSandboxAuthorization` and
  `WorkStore::bound_sandbox_authorization(work_id, intent_id)` already provide
  the live exact authority that the coordinator must sample before claim and
  again before dispatch. A run row must not replace this check.
- `WorkRuntimeRegistry` already owns attachment keyed by Work, intent, binding
  digest, and runtime generation, so a second registry would be duplication.
- `work_server` currently opens WorkStore, constructs the execution runtime,
  then acquires `WorkServerLease` before listeners. The unit must move recovery
  after lease acquisition and before runtime-registry/listener publication, as
  both candidates require.
- The product pins `quantum-agent-harness = 0.0.3` over Quantum 0.0.1. The
  actual API has `RunOpts::{checkpoint_id, checkpoint_ns, checkpoint_map,
  run_id}`, `Input::Resume`, `Durability::Sync`, `RunControl`, and the
  `BaseCheckpointSaver` custom seam. No SQLite saver is compiled. This supports
  deferring saver qualification without weakening the ledger.

## Candidate A findings

### Blocking correction before implementation

`quantum_runs.latest_checkpoint_id` cannot identify the declared checkpoint
primary key `(run_id, checkpoint_namespace, checkpoint_id)`. Checkpoint IDs are
not proven globally unique across namespaces, and Quantum's real resume API
explicitly carries `checkpoint_ns` and `checkpoint_map`. As written, two
namespaces can contain the same ID and make “latest checkpoint” ambiguous.

The corrected A schema must store both latest namespace and ID, enforce their
nullability together, and use a composite FK back to the same run. Parent
checkpoint identity must likewise retain namespace. Resume must load the exact
saved `CheckpointConfig`/map or reconstruct and verify it through the saver; it
must never select by ID alone.

### Required clarification

`graph_revision_sha256` is the right invariant, but A does not define its
authoritative source. Before implementation, define a server-owned,
reproducible graph manifest/revision digest and prove the current binary can
construct that pinned revision. A constant supplied by a renderer or a hash of
arbitrary runtime input would not satisfy the pin.

### Mechanical compile correction

The shown path
`quantum_agent_harness::quantum::graph::RunControl` is not exported by the
installed harness. Use the actual prelude/re-exported Quantum path (for
example `quantum_agent_harness::prelude::RunControl`). This is not an
architecture objection.

### Unsupported self-score

A's 30/30 self-score is not supported while its persisted latest-checkpoint
address is incomplete and its first PR remains a four-table/triggers/recovery
slice rather than a minimal single-table change.

## Candidate B findings

### Blocker: no graph revision pin

B keys a logical run only by the exact sandbox binding. The same binding can
survive a product upgrade while graph factories, prompts, middleware, tools,
or state channels change. B then reuses the same stable checkpoint thread
without a stored graph ID/revision. That permits retry or resume against graph
code different from the code that created the checkpoint. Metadata added at
invocation time is evidence, not a durable precondition, so this cannot be
repaired by metadata alone.

### Blocker: observations are not bounded in total

B bounds one payload and one page, but `last_event_sequence` has no maximum and
the event table has no per-run budget or overflow transition. The document
explicitly postpones that decision. Lifecycle-only output is still unbounded
because repeated safe pre-dispatch failures can create arbitrarily many retry
attempts/events. This contradicts the grounding's requirement that
observations be bounded and leaves disk growth outside the state machine.

### Unsupported boundary assumptions

- `claim_quantum_run` accepts only Work/intent and says it selects immutable
  rows, but it does not state that it internally calls the existing live
  `bound_sandbox_authorization` boundary. Relying only on an external attach
  call makes authorization a coordinator convention rather than a typed
  mutation precondition.
- Event `kind` is database-constrained only by a lowercase regex even though
  B claims typed external/database states. Exact schema/open verification must
  reject unknown lifecycle/observation kinds, not deserialize them as an
  open-ended string.
- `owner_instance_id` is shown as a raw bounded string despite the claim that
  external/database identities are parsed into typed Rust states. Use a
  canonical private process-instance type.

## Grafts from B into A

Only these two B ideas should be grafted. Keep A's run and attempt states,
graph pin, event cap, terminal semantics, and recovery classifications.

1. **Composite checkpoint address.** Adopt B's paired namespace/ID run pointer
   and same-run composite FK. Extend the receipt with the bounded
   `checkpoint_map`/parent namespace needed by Quantum's real
   `CheckpointConfig`. This replaces A's ID-only pointer; it does not import
   B's run states or unbounded event model.
2. **Prepare and reserve locally before the dispatch marker.** Construct the
   pinned graph and qualified saver and reserve the exact process-local handle
   while the attempt is still `claimed`. Any failure here can durably become
   `failed_before_dispatch/retryable`. Commit A's dispatch marker only after
   local preparation succeeds, then start/poll `invoke` exactly once. The
   marker must still precede every model/tool effect, so no B state-machine
   averaging is needed.

## Rejected grafts

- Do not adopt B's graph-unpinned logical identity.
- Do not adopt B's unbounded event tail or defer overflow behavior.
- Do not replace A's explicit `outcome_unknown` with a generic UI-oriented
  `needs_attention` state; the former records why automatic execution is
  forbidden and can be projected as needs-attention at the client boundary.
- Do not merge A's `claimed/dispatched` attempt model with B's
  `claimed/dispatching/running` model. A single conservative marker before
  invocation is sufficient; additional process states do not prove that an
  external effect did or did not occur.

## Recommended first PR after synthesis

Use A's v8 ledger and state machine, with the composite checkpoint correction,
graph-pin source specified, and hard event budget retained. Keep the first PR
to WorkStore schema/types/CAS/event/recovery plus pre-listener classification;
do not add HTTP, a real graph, a model, a saver dependency, registry run
handles, or a Python fallback. RED tests must prove v7 preservation, one exact
run, singular concurrent claim, request-byte idempotency, pre-marker safe
recovery, post-marker ambiguity, stale-capability rejection, atomic state plus
event, event-cap terminal behavior, typed corruption rejection, and real
two-process startup classification on Linux and Windows.
