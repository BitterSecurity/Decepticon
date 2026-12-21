# Accepted Quantum run ownership Unit 6 architecture

## Goal

Make the admitted exact Work runtime the durable owner of one Quantum run and provide the current-main foundation for real Quantum invocation, checkpoint resume, bounded observation, and shared clients. This unit must remove a missing Rust/Quantum ownership boundary. It must not create a second authorization model or a Python/LangGraph fallback.

## Arena result

Candidate A is the base. The independent cross-judge scored A 26/30 and B 25/30. The deciding requirements are a durable graph revision pin and a finite event ledger. Candidate B is not used as a second state machine.

Accepted grafts from B are limited to:

1. Persist the complete checkpoint namespace and ID, plus the exact bounded checkpoint configuration needed to reconstruct Quantum resume.
2. Build the pinned graph, open the qualified saver, and reserve the process-local handle while the attempt is still pre-dispatch. Record the durable dispatch marker only after local preparation succeeds and immediately before the first Quantum poll.

Candidate A's incorrect `RunControl` path is replaced with the installed `quantum_agent_harness::prelude::RunControl` export.

## Single ownership model

- `ExecutionIntent` and `SandboxBinding` remain the only durable execution authority.
- `WorkStore` owns logical run identity, attempt arbitration, state transitions, ordered events, checkpoint receipts, and restart classification.
- `WorkRuntimeRegistry` continues to own exact OpenShell transport and daemon attachment. A separate private map owns only live Quantum task and cancellation handles.
- A future graph coordinator consumes those owners. It cannot authorize a run or mutate raw rows.
- Clients use the future authenticated Work service contract. They never supply binding digests, runtime generations, graph pins, checkpoint thread IDs, attempt capabilities, or state strings as authority.

## Canonical identities

```rust
pub struct QuantumRunId(Uuid);
pub struct QuantumAttemptId(Uuid);
pub struct RunRequestId(Uuid);
pub struct ProcessInstanceId(Uuid);
pub struct ClaimToken([u8; 32]);

pub struct ExactQuantumRunKey {
    work_id: WorkId,
    intent_id: ExecutionIntentId,
    binding_digest: BindingDigest,
    runtime_generation: RuntimeGeneration,
}
```

The exact key can be constructed only from a fresh `BoundSandboxAuthorization`. Database copies of its fields form the immutable foreign key and audit record. They do not replace live reauthorization.

One logical run exists for one exact key. The server generates a stable `checkpoint_thread_id` once. Every process attempt gets a new attempt ID and uses it as Quantum's `run_id`.

## Authoritative graph pin

The run stores `graph_id` and `graph_revision_sha256`. They come from a server-owned `SupportedWorkGraph` enum, not from HTTP, desktop, TUI, configuration strings, or graph input.

```rust
enum SupportedWorkGraph {
    WorkV1,
}

impl SupportedWorkGraph {
    fn manifest(&self) -> &'static GraphManifest;
    fn pin(&self) -> RunGraphPin;
    fn build(&self, exact: WorkToolScope) -> Result<Graph, GraphBuildError>;
}
```

`GraphManifest` is a checked-in canonical manifest with a stable graph ID, state contract version, prompt revision, tool-contract revision, middleware revision, and Quantum API contract version. Its canonical bytes produce the stored SHA-256. A build/test gate proves each supported manifest has a builder and that the builder reports the same pin.

Stored history and executable support are separate types. WorkStore parses every syntactically valid immutable `StoredGraphPin` and preserves old runs even when the current binary no longer carries their builder. Dispatch calls `SupportedWorkGraph::resolve(&stored_pin)` and returns typed `UnsupportedGraphRevision` when no exact builder exists. Start and resume cannot change the persisted pin or substitute the current version. `ensure_quantum_run` returns the existing run only when its stored pin equals the requested server pin; a mismatch is a conflict and never an update. This lets upgrades inspect terminal and paused history without silently resuming it under different code or making the whole WorkStore unreadable.

The first ledger PR may use the typed pin in WorkStore tests but does not claim that the production Work graph exists. The next graph unit must add the real manifest and builder before enabling start.

## Canonical state machines

Logical run states are:

```text
ready -> claimed -> running -> completed
                  |        -> failed
                  |        -> paused
                  |        -> cancel_requested -> cancelled
                  |                            -> outcome_unknown
                  -> outcome_unknown
claimed -> retryable only when dispatch was durably proven absent
retryable -> claimed through explicit retry
paused -> claimed through explicit checkpoint-addressed resume
```

Attempt states are:

```text
claimed -> failed_before_dispatch
claimed -> dispatched -> completed
                      -> paused
                      -> failed_after_dispatch
                      -> cancel_requested -> cancelled
                                           -> outcome_unknown
                      -> outcome_unknown
```

Terminal automatic-execution states are `completed`, `failed`, `cancelled`, and `outcome_unknown`. `outcome_unknown` may be projected as `needs_attention` to clients but stays distinct in durable storage. No automatic retry or resume is allowed from it.

Retry is legal only from `retryable`, which proves dispatch never committed. Resume is legal only from `paused` and must name the exact selected checkpoint configuration. Resume never replays initial `Input::Value`; it uses `Input::None` or `Input::Resume` with `strict_resume=true`.

## Schema v8

Migration v7 to v8 is additive and runs under the existing init lock and `BEGIN IMMEDIATE`. It verifies v7 first, creates an exact composite unique index on the binding, creates the four ledger tables and exact triggers/indexes, sets `user_version = 8` last, runs exact-schema/data verification and `foreign_key_check`, and does not synthesize runs for existing bindings.

The tables are:

1. `quantum_runs`
   - immutable run ID and exact binding fields
   - stable checkpoint thread ID
   - server-owned graph ID and graph revision SHA-256
   - typed logical state
   - active attempt ID
   - latest attempt ordinal
   - next event sequence bounded to 1 through 4097
   - `resume_checkpoint_namespace` and `resume_checkpoint_id`, null together
   - revision and timestamps
2. `quantum_run_attempts`
   - immutable attempt ID, run ID, ordinal, operation, request ID and request digest
   - owner process ID and SHA-256 of the private claim token
   - optional exact resume checkpoint namespace, ID, and resume-value digest
   - typed attempt state and dispatch/finish timestamps
   - unique `(run_id, ordinal)` and `(run_id, request_id)`
   - partial unique index allowing one active attempt per run
3. `quantum_run_events`
   - append-only `(run_id, sequence)` primary key
   - optional same-run attempt ID
   - allowlisted lifecycle/observation kind
   - canonical JSON payload, payload SHA-256, and timestamp
   - 64 KiB database payload ceiling with tighter Rust variant bounds
4. `quantum_run_checkpoints`
   - immutable same-run checkpoint namespace and ID
   - attempt ID, parent namespace and ID, saver kind
   - bounded canonical `checkpoint_map_json`
   - checkpoint configuration SHA-256 and metadata SHA-256
   - observed event sequence and attachment timestamp

The run's resume checkpoint pointer is a same-run composite foreign key. Parent checkpoint identity also includes namespace. Checkpoint IDs are never assumed globally unique. Ordinary saver checkpoint receipts never update the resume pointer. Only the atomic `dispatched -> paused` transition after synchronous saver flush may select it. Resume loads and hash-verifies the stored namespace, ID, bounded checkpoint map, stable thread, and graph pin before it claims another attempt.

Events are finite. Sequences 1 through 4094 may hold ordinary lifecycle and observation events. Sequence 4095 is reserved for `event_budget_exhausted`, cancellation, or an earlier terminal result. Sequence 4096 is reserved for the final terminal result after a committed budget-exhaustion cancellation. A claim is rejected unless enough ordinary capacity remains for its claim and dispatch events plus a terminal result. Retry and resume cannot begin when that capacity is absent. A request that finds an inactive retryable or paused run without sufficient capacity closes it fail-closed with a terminal `outcome_unknown` event when storage is available.

When a running event writer reaches the ordinary limit, it atomically appends `event_budget_exhausted` at 4095 and commits `cancel_requested`, then asks `RunControl` to cancel. The acknowledged cancellation or ambiguous outcome commits at 4096. Quantum's synchronous event callback cannot return an error, so the bridge records its writer failure, requests cancellation, joins the writer, and refuses to report success. If the exhaustion or failure event itself cannot commit, the durable attempt remains active. After storage recovers, process restart classifies it as `outcome_unknown` and uses the remaining reserved slot. No path invents a successful result.

Events and checkpoint receipts cannot be updated or deleted. Unknown enum values, kinds, IDs, timestamp/state combinations, syntactically invalid graph pins, checkpoint configurations, active-attempt pointers, event tails, or foreign identities fail closed as `InvalidStoredState`. A valid but unsupported stored graph pin remains readable and is rejected only at the dispatch boundary.

## Typed WorkStore boundary

The first implementation provides typed operations equivalent to:

```rust
async fn ensure_quantum_run(
    &self,
    authorization: &BoundSandboxAuthorization,
    graph: &RunGraphPin,
) -> Result<QuantumRun>;

async fn claim_quantum_attempt(
    &self,
    run: &QuantumRunId,
    expected_revision: u64,
    request: &RunRequestId,
    operation: ClaimOperation<'_>,
    process: &ProcessInstanceId,
    input_sha256: &Sha256Digest,
) -> Result<ClaimDecision, RunClaimError>;

async fn commit_quantum_dispatch(
    &self,
    claim: &AttemptClaim,
) -> Result<DispatchedAttempt, RunTransitionError>;

async fn request_quantum_cancel(
    &self,
    dispatch: DispatchedAttempt,
    reason: CancelReason,
) -> Result<CancelRequestedAttempt, RunTransitionError>;

async fn finish_quantum_attempt(
    &self,
    dispatch: &DispatchedAttempt,
    outcome: VerifiedNonCancelledOutcome,
) -> Result<QuantumRun, RunTransitionError>;

async fn finish_cancelled_quantum_attempt(
    &self,
    cancel: &CancelRequestedAttempt,
    outcome: VerifiedCancellationOutcome,
) -> Result<QuantumRun, RunTransitionError>;

async fn classify_abandoned_quantum_attempts(
    &self,
    current_process: &ProcessInstanceId,
) -> Result<RecoveryReport>;

async fn quantum_run_events(
    &self,
    run: &QuantumRunId,
    after: u64,
    limit: NonZeroU16,
) -> Result<EventPage>;
```

Every mutation uses one transaction, an expected revision, the exact attempt and the claim-token hash, and requires exactly one affected row. State projection and its lifecycle event commit together. `request_quantum_cancel` consumes the dispatched capability and returns a new cancel-requested capability after advancing state and revision. A normal dispatched completion cannot report `Cancelled`; only the cancel-requested capability can commit verified cancellation or ambiguity. Event-budget exhaustion uses this same transition.

A repeated request ID with identical operation and input returns the prior attempt without returning a claim capability. Reusing it with different bytes fails. No public function accepts arbitrary lifecycle event kind or raw authority fields.

## Dispatch and restart ordering

Future invocation ordering is fixed:

1. Attach and live-revalidate the exact `WorkRuntimeBinding`.
2. Ensure or load the exact logical run and claim one attempt.
3. Revalidate the binding.
4. Build the pinned graph, open the qualified saver, and install an exact non-runnable registry reservation while the attempt is still `claimed`. The reservation contains no spawned task and no pollable invoke future.
5. On any failure, atomically record `failed_before_dispatch`, append its event, remove the exact handle, and make the run `retryable`.
6. Commit `dispatched` and its event.
7. Release the reservation by spawning or polling the Quantum future exactly once. The registry refuses release without the returned dispatched capability. The durable marker must precede every model or tool effect.
8. Join the ordered event writer, wait for synchronous saver writes, inspect/attach the exact checkpoint, and commit one pause or terminal state with its event.

After the exclusive Work server lease is acquired and before runtime construction or listener publication, startup classification does this and never invokes Quantum:

- foreign `claimed` attempt with no dispatch timestamp becomes `failed_before_dispatch`; the run becomes `retryable`;
- `dispatched` or `cancel_requested` becomes `outcome_unknown`;
- inactive and terminal rows remain unchanged;
- a second classification is a no-op.

If classification fails, the server does not publish its endpoint.

## First PR

The first PR contains only:

- schema v8 with exact verification;
- typed run, attempt, event, and checkpoint-receipt models;
- run ensure, claim, dispatch, pre-dispatch failure, terminal transition, event page, and restart classification boundaries;
- pre-listener startup classification in `work_server`;
- no HTTP route, model, graph invocation, saver dependency, registry run handles, client changes, or Python fallback.

RED tests must prove v7 preservation, lazy exact run creation, singular concurrent claim across separate WorkStore handles, byte-bound idempotency, stale capability rejection, pre-dispatch safe restart, post-dispatch ambiguity, retry/resume separation, atomic state plus event, finite event-cap behavior, typed corruption rejection, and real two-process startup classification on Linux and native Windows.

## Next units

1. Qualify and integrate a durable local Quantum saver against the exact checkpoint receipt and graph pin on Linux and Windows.
2. Add the process-local invocation registry, bounded event bridge, deterministic no-tool Quantum graph, cancellation, pause, and strict resume.
3. Add authenticated start/status/events/retry/resume/cancel routes over TCP and local attach.
4. Move the admitted real Work graph and tools behind the same coordinator.
5. Migrate CLI, TUI, MCP, skills, and Desktop to this one contract without a Python fallback.
6. Switch installation and Compose defaults, remove legacy execution paths, verify upgrades/data, and run the final product resource comparison.

## Rejected alternatives

- A second `WorkRunIntent` authority.
- One logical run per process attempt.
- A process-local mutex as durable arbitration.
- Calling Quantum before the dispatch marker.
- Automatic invocation after restart.
- Treating any saved checkpoint as safe resume proof.
- A shared retry/resume operation.
- Caller-selected binding, graph, checkpoint thread, or scope.
- Best-effort workspace JSONL as the product event stream.
- Memory or Python/LangGraph fallback when the durable saver is unavailable.
- PostgreSQL as the local desktop default.
- Adding the unqualified SQLite saver to this ownership PR.
- Merging Candidate B's extra `dispatching/running` attempt states into this state machine.

