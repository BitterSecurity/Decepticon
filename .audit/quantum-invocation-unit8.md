# Quantum invocation Unit 8 accepted design

Base: `origin/main@8288852eccf66c452fcf8a6d42bcc7d042b25ce4`

## Goal and boundary

Run the graph pinned by a durable `QuantumRun` through Quantum Agent 0.0.1, the exact live
`WorkRuntimeBinding`, the official Unit 7 saver, and the Unit 6 run ledger. One detached owner
must retain every linear authority across client disconnects and SQLite acknowledgement loss.
The public contract is reusable by HTTP, CLI, TUI, MCP, skills, and Tauri. It does not expose a
graph, saver, dispatch capability, raw stream event, `RunOpts`, or `RunControl`.

This unit does not switch Compose. It does expose the first production Work route and assemble the
standard Decepticon coordinator and specialists, because an invocation implementation with no
production composition root is unreachable code rather than a completed runtime boundary. Later
client and default-path units must consume this route and contract rather than build another
runtime.

## Decision

Add one `QuantumInvoker`. Its synchronous `invoke` method installs a process-owned registry entry
and spawns the detached owner before returning a handle. Dropping every handle cannot abort the
owner. Explicit cancellation is the only client cancellation operation.

The owner has three internal actors with separated authority:

1. The owner/ledger loop alone owns the `DispatchedAttempt` or its retained pending successor.
2. The graph runner alone owns the non-cloneable `ActiveQuantumSaver` and returns only a typed
   `QuiescentQuantumSaver` after Quantum Agent has flushed saves and the saver has no in-flight or
   poisoned work.
3. The synchronous event sink owns no durable authority. It projects a bounded non-secret event
   and uses `try_send` into one bounded FIFO queue.

Every SQLite transition that could lose its acknowledgement uses a caller-owned pending type and
an exact resolver. The unsafe by-value observation and cancellation APIs are removed after their
callers and tests migrate.

## Public product contract

```rust
#[derive(Clone)]
pub struct QuantumInvoker {
    inner: Arc<InvokerInner>,
}

#[derive(Clone, Debug)]
pub struct QuantumInvocationRequest {
    pub run_id: QuantumRunId,
    pub expected_revision: u64,
    pub request_id: RunRequestId,
    pub operation: QuantumInvocationOperation,
}

#[derive(Clone, Debug)]
pub enum QuantumInvocationOperation {
    Start { input: serde_json::Value },
    Retry { input: serde_json::Value },
    Resume { value: serde_json::Value },
}

pub struct QuantumInvocation {
    run_id: QuantumRunId,
    status: tokio::sync::watch::Receiver<QuantumInvocationStatus>,
    commands: tokio::sync::mpsc::Sender<InvocationCommand>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum QuantumInvocationStatus {
    Preparing,
    Running { durable_event_sequence: u64 },
    Cancelling,
    Completed,
    Paused,
    Failed { code: String },
    Cancelled,
    OutcomeUnknown { reason: String },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum QuantumInvocationResult {
    Completed { run: QuantumRun },
    Paused { run: QuantumRun, checkpoint: QuantumCheckpointReceipt },
    Failed { run: QuantumRun, code: String },
    Cancelled { run: QuantumRun },
    OutcomeUnknown { run: QuantumRun, reason: String },
}

impl QuantumInvoker {
    pub fn invoke(
        &self,
        request: QuantumInvocationRequest,
    ) -> Result<QuantumInvocation, QuantumInvocationError>;
}

impl QuantumInvocation {
    pub fn run_id(&self) -> &QuantumRunId;
    pub fn status(&self) -> QuantumInvocationStatus;
    pub async fn changed(&mut self) -> Result<QuantumInvocationStatus, QuantumInvocationError>;
    pub async fn request_cancel(&self) -> Result<(), QuantumInvocationError>;
    pub async fn wait(self) -> Result<QuantumInvocationResult, QuantumInvocationError>;
}
```

The in-process registry is keyed by `(run_id, request_id)` and stores a canonical request digest.
An identical request attaches to the same owner. A different digest with the same request ID is a
conflict. A different request for the same active run is rejected. After restart, a new owner may
inspect and reconcile the durable request but must never re-invoke an already dispatched attempt.

The composition boundary supplies both live runtime authority and graph construction:

```rust
pub(crate) trait QuantumGraphCatalog: Send + Sync + 'static {
    fn resolve(
        &self,
        pin: &StoredGraphPin,
        runtime: Arc<WorkRuntimeBinding>,
    ) -> Result<Arc<quantum_agent_harness::prelude::Graph>, QuantumInvocationError>;
}

impl QuantumInvoker {
    pub(crate) fn new(
        store: WorkStore,
        process_id: ProcessInstanceId,
        runtimes: Arc<WorkRuntimeRegistry>,
        graphs: Arc<dyn QuantumGraphCatalog>,
    ) -> Self;
}
```

The catalog compares the complete graph ID and revision digest. Tool closures receive only the
exact attached runtime. A request cannot substitute a graph, binding, intent, or sandbox.

## Production composition addendum

Accepted by the root owner on 2026-12-22 after the first implementation reached the all-target
Clippy gate with no production caller. The implementation commit `0a9bfaa9` remains the reviewed
invocation core. This addendum expands the same unit instead of hiding the dead boundary with
visibility changes, lint allowances, or a catalog that rejects every graph.

### Traced systems

- `bin/server.rs` assembles API graphs through a process-wide `LocalBindingResolver`. That resolver
  selects a workspace from graph state and is not valid for a Work run already pinned to one
  `WorkRuntimeBinding`.
- `bin/work_server.rs` owns the `WorkStore`, `WorkRuntimeRegistry`, OpenShell connection, service
  shutdown token, HTTP router and local router. It is therefore the only composition root that can
  join the durable run, exact live binding and process-owned invocation owner without IPC.
- `WorkRuntimeBinding` owns the admitted daemon and immutable four-field runtime key. It is the
  only authority a Work graph may capture.
- `model_route::resolve` and `execution_graph::{SpecialistEnvironment, CoordinatorEnvironment}`
  already own model selection and the standard role topology. The Work composition must reuse
  these builders and replace only their process-wide tool resolver with a binding-scoped adapter.
- `WorkStore::ensure_quantum_run` already makes the graph pin immutable. No client may supply that
  pin or choose a graph.

### Shapes compared

#### A. One Work Quantum runtime owner

```rust
pub(crate) struct WorkGraphCatalog {
    pin: RunGraphPin,
    config: WorkGraphConfig,
}

pub(crate) struct WorkQuantumRuntime {
    store: WorkStore,
    pin: RunGraphPin,
    invoker: QuantumInvoker,
}

impl WorkQuantumRuntime {
    pub(crate) async fn invoke(
        &self,
        work_id: &WorkId,
        intent_id: &str,
        request_id: RunRequestId,
        operation: WorkQuantumOperation,
    ) -> Result<QuantumInvocation, WorkQuantumError>;
}
```

The Work server constructs one immutable catalog template at startup. `WorkQuantumRuntime` owns the
server-selected pin and invoker. Its operation method loads the exact bound authorization, derives
Start and Retry input from the approved chat transcript, ensures the one run with its private pin,
and invokes the detached owner. The HTTP and local routers receive only this service. The catalog
builds a fresh graph from the second live `WorkRuntimeBinding`. It does not cache a graph across
bindings.

#### B. Route-owned store calls and registry-cached graphs

The handler could load authorization, choose a pin, create a run and call the invoker while
`WorkRuntimeRegistry` cached a graph beside each binding. This gives the route durable identity
authority, gives the registry model configuration authority, and leaves graph lifetime coupled to
an attach cache. A stale cached graph could survive a changed binding or model configuration. It
also creates a second way to prepare inputs and ensure runs.

Choose A. One service owns graph selection and invocation. The registry continues to own only live
OpenShell bindings. The route remains an adapter.

### Exact graph revision

`WorkGraphCatalog` reads one checked-in canonical `GraphManifest` for `decepticon-work-v1`. The
manifest contains the stable graph ID, the state contract version, the prompt revision, the tool
contract revision, the middleware revision, the standard role-roster revision and the Quantum API
contract version. Its canonical bytes produce `graph_revision_sha256`.

A build and test gate recomputes each revision from the exact checked-in source or asset inventory
that the Work graph compiles. The build fails when the manifest is stale. The catalog reports the
same pin that the builder registers. A valid stored pin remains readable when the current binary no
longer supports it, but dispatch returns `UnsupportedGraphRevision`. Runtime model credentials,
secret bytes and client input never affect the graph pin. Supporting resume under a new manifest
requires a retained exact builder or an explicit compatibility decision. The catalog cannot silently
substitute its current builder.

### Binding-scoped graph assembly

Add one private `WorkGraphScope` around `Arc<WorkRuntimeBinding>`. It accepts only the sandbox root
`/workspace`, returns only that binding's daemon, and implements the Harness filesystem transport
for that daemon. Work-specific backend, bash, verification and browser adapters use this scope.
The catalog reuses `SpecialistEnvironment` and `CoordinatorEnvironment` to build the coordinator
and every standard specialist. It does not instantiate the API server's global
`LocalBindingResolver`, development backend, planning graph, public-web sandbox, KG writer or
OpsControl client. Those omissions are named in the revision capability manifest and remain
separate, explicit product units.

The Work graph selects `RuntimeEventsOnly` for every coordinator and specialist. It keeps
summarization but omits both legacy workspace event writers. The API server explicitly keeps
`LegacyWorkspaceFile` until its client path migrates. Unit 8's redacted durable event ledger is the
only observation authority for the Work route.

### Product route and input ownership

The shared Work router adds one work- and intent-scoped invocation resource. The request contains a
bounded request ID and one operation only:

```rust
#[serde(tag = "operation", rename_all = "snake_case")]
enum WorkQuantumOperation {
    Start,
    Retry,
    Resume { value: serde_json::Value },
}
```

Start and Retry never accept graph input from the client. The service rebuilds the chronological
approved intake context, appends the fixed instruction to read `/workspace/plan/roe.json`, and sets
`workspace_path` to `/workspace`. It verifies the exact execution intent and completed approved turn
before and after reading the context. Resume accepts only the bounded canonical JSON value required
by the verified saver receipt. The route returns a finite view of run ID, durable revision and
invocation status. A work-scoped GET returns the durable run and redacted event page. It rejects a
run whose work or intent differs from the path.

`QuantumInvoker::new` receives the shutdown token directly. It must not depend on
`WorkExecutionRuntime` merely to retrieve that token. `WorkExecutionRuntime` stores an optional
`Arc<WorkQuantumRuntime>` alongside the existing registry. With no model route or OpenShell
registry, invocation routes return `execution_not_configured`. They do not construct a reject-all
catalog.

### New RED gates

1. A configured production router starts a real fake-model graph through the exact server-selected
   pin, exposes only redacted durable events and creates no legacy workspace event log.
2. A client-supplied graph, binding, workspace or raw RunOpts has no request shape and is rejected
   as unknown input.
3. Changing a checked-in behavior manifest revision changes the pin. A syntactically valid stored
   pin with no exact builder remains readable but cannot dispatch.
4. A binding change between first and second attach closes the claim before dispatch and records no
   model or tool effect.
5. HTTP and local routers share the same `WorkQuantumRuntime` and idempotent request digest.

The non-live RED harness may replace the private invocation-runtime backend, but it must not create
a synthetic `WorkRuntimeBinding`. The production binding keeps non-optional admission source,
transport, daemon and identity fields; its accessors remain total and do not gain test-driven
`expect` branches. The private backend exposes the first authorization key and the second
attach-plus-graph-resolution operation needed by the durable owner. Its production implementation
alone combines `WorkRuntimeRegistry` with `QuantumGraphCatalog`; a test implementation supplies a
key sequence and compiled graph while the request still crosses the actual shared router,
`QuantumInvoker`, `WorkStore` and durable readback. The separate live OpenShell gate proves the
production backend implementation and exact second-binding behavior.

Strengthened RED commit `c650f620` applies that boundary. Its five cases create an approved Work
and exact sandbox binding in the real `WorkStore`, submit through the authenticated HTTP and local
Axum routers, use the actual `QuantumInvoker`, and read the durable run and redacted event page
back. A scripted private backend supplies only the two authorization keys and compiled graph. It
cannot bypass the invoker, store, route or terminal transitions. A changed second key rejects before
catalog resolution, and an unsupported pin is persisted, reopened and rejected by an actual route
dispatch with no model effect. The focused compile reaches these fixtures and fails only because the
production graph manifest, runtime observation policy, Work runtime owner and route attachment do
not exist yet.

## Live authorization sequence

The durable run is identity evidence, not live authorization. The owner must:

1. Load the run and compare `expected_revision`.
2. Call `WorkRuntimeRegistry::attach(run.work_id, run.intent_id)` before claim.
3. Compare all four `WorkRuntimeKey` fields with the run's work, intent, binding digest, and runtime
   generation.
4. Prepare the official saver. Do not resolve or capture the graph from the first binding.
5. Claim Start, Retry, or verified Resume.
6. Call `attach` again immediately before dispatch. It performs the current A-observe-B admission
   and daemon health check. Require the same complete key.
7. Resolve the exact graph against the second binding. The graph captures only that fresh binding.
8. If revalidation or graph resolution fails, close the claim through a retained pre-dispatch
   failure resolver. If both succeed, dispatch and activate the saver exactly once.

No model or tool effect occurs before step 8. The bound transport continues to revalidate admission
on tool calls after dispatch.

## Linear work-store types

### Dispatch, activation, and pre-dispatch failure

```rust
pub(crate) enum PreparedInvocationClaim {
    Fresh { claim: AttemptClaim, saver: PreparedQuantumSaver },
    Resume(Box<VerifiedResumeAttemptClaim>),
}

pub(crate) struct PendingInvocationDispatch { /* claim, saver, commit phase */ }

pub(crate) enum InvocationDispatchResolution {
    Claimed(PreparedInvocationClaim),
    Dispatched { dispatch: DispatchedAttempt, saver: ActiveQuantumSaver },
    Closed(QuantumRun),
}

impl WorkStore {
    pub(crate) async fn commit_invocation_dispatch(
        &self,
        pending: &mut PendingInvocationDispatch,
    ) -> Result<(), QuantumRunError>;
    pub(crate) async fn resolve_invocation_dispatch(
        &self,
        pending: &mut PendingInvocationDispatch,
    ) -> Result<(), QuantumRunError>;
    pub(crate) async fn commit_invocation_rejection(
        &self,
        pending: &mut PendingInvocationDispatch,
        reason: PreDispatchFailure,
    ) -> Result<(), QuantumRunError>;
    pub(crate) async fn resolve_invocation_rejection(
        &self,
        pending: &mut PendingInvocationDispatch,
    ) -> Result<(), QuantumRunError>;
}

impl PendingInvocationDispatch {
    pub(crate) fn finish(
        &mut self,
    ) -> Result<InvocationDispatchResolution, QuantumRunError>;
}
```

The pending object retains the prepared saver and claim until either exact dispatch activation or
exact pre-dispatch closure is known. Fresh and verified-resume paths share this one contract.

### Observation commit

```rust
pub(crate) struct QuantumObservationOrdinal(NonZeroU32);

pub(crate) enum DurableQuantumObservation {
    AssistantText { text: String, truncated: bool },
    ToolLifecycle {
        call_id_sha256: Sha256Digest,
        tool_name: Option<String>,
        phase: ToolPhase,
    },
    Interrupted { count: u32 },
    GraphStopped { outcome: DurableGraphOutcome },
}

pub(crate) struct PendingQuantumObservation { /* dispatch, ordinal, digest, phase */ }

pub(crate) enum ObservationCommitResolution {
    Absent(DispatchedAttempt),
    Recorded(DispatchedAttempt),
    CancelRequested(CancelRequestedAttempt),
}

impl DispatchedAttempt {
    pub(crate) fn prepare_observation(
        self,
        observation: DurableQuantumObservation,
    ) -> Result<PendingQuantumObservation, QuantumRunError>;
}

impl WorkStore {
    pub(crate) async fn commit_quantum_observation(
        &self,
        pending: &mut PendingQuantumObservation,
    ) -> Result<(), QuantumRunError>;
    pub(crate) async fn resolve_quantum_observation(
        &self,
        pending: &mut PendingQuantumObservation,
    ) -> Result<(), QuantumRunError>;
}

impl PendingQuantumObservation {
    pub(crate) fn finish(
        &mut self,
    ) -> Result<ObservationCommitResolution, QuantumRunError>;
}
```

`DispatchedAttempt` privately tracks the last durable event sequence and next observation ordinal.
Only a resolved commit advances them. The old public
`append_quantum_observation(DispatchedAttempt, ...)` is deleted in the same unit.

### Cancellation and terminal commit

```rust
pub(crate) struct PendingQuantumCancel { /* dispatch, reason, phase */ }
pub(crate) enum CancelCommitResolution {
    Absent(DispatchedAttempt),
    Requested(CancelRequestedAttempt),
}

pub(crate) enum TerminalAuthority {
    Running(DispatchedAttempt),
    Cancelling(CancelRequestedAttempt),
}

pub(crate) enum TerminalIntent {
    Completed,
    Paused(QuantumCheckpointReceipt),
    Failed { code: BoundedFailureCode },
    Cancelled,
    OutcomeUnknown { reason: BoundedOutcomeReason },
}

pub(crate) struct PendingQuantumTerminal { /* authority, intent, phase */ }
pub(crate) enum TerminalCommitResolution {
    Active(TerminalAuthority),
    Closed(QuantumRun),
}

impl PendingQuantumCancel {
    pub(crate) fn finish(
        &mut self,
    ) -> Result<CancelCommitResolution, QuantumRunError>;
}

impl PendingQuantumTerminal {
    pub(crate) fn finish(
        &mut self,
    ) -> Result<TerminalCommitResolution, QuantumRunError>;
}
```

Cancel and terminal commits have `commit`, `resolve`, and `finish` operations matching the pending
observation shape. Exact immutable lifecycle rows are sufficient, so they require no second table.
Raw Quantum failure text is never durable.

## Official saver and quiescent typestate

`Saver` stays private to `quantum_saver.rs`.

```rust
pub(super) struct QuiescentQuantumSaver {
    active: ActiveQuantumSaver,
    current_outputs: BTreeMap<String, RawAddress>,
}

pub(super) struct QuantumSaverInvocation {
    pub graph: Result<(), quantum_agent_harness::prelude::Fail>,
    pub saver: Result<QuiescentQuantumSaver, WorkStoreError>,
}

impl ActiveQuantumSaver {
    pub(super) async fn invoke_compiled(
        self,
        graph: Arc<quantum_agent_harness::prelude::Graph>,
        input: quantum_agent_harness::prelude::Input,
        opts: quantum_agent_harness::prelude::RunOpts,
        sink: impl FnMut(quantum_agent_harness::quantum_agent::pregel::Event) + Send,
    ) -> QuantumSaverInvocation;
}
```

Quantum Agent may return `Ok` or `Err(Fail)`. In either case, it awaits submitted saver work before
returning. Zero in-flight saver work, no saver poison, and a final read of `latest_outputs` construct
`QuiescentQuantumSaver` independently of the graph result. A clean flushed graph error may have
checkpointed output and may be sealed. Saver poison, a saver flush failure, or an unprovable close
cannot construct the typestate and leads to OutcomeUnknown. Resume predecessor selections remain
read scope and ancestry only. They never seed the new attempt's selected frontier. The invocation
seal selects current-attempt outputs only, requires a committed root for Completed or Paused, and
includes the exact dependency and ancestor closure.

The seal uses the final durable `GraphStopped` event sequence:

```rust
pub(crate) struct PendingQuantumInvocationSeal {
    state: PendingInvocationSealState,
}

enum PendingInvocationSealState {
    Prepared {
        saver: QuiescentQuantumSaver,
        dispatch: DispatchedAttempt,
        observed_event_sequence: u64,
    },
    Attesting(PendingQuantumAttestation),
    Confirmed(SealedQuantumInvocation),
    Exhausted,
}

pub(crate) enum SealedQuantumInvocation {
    Checkpointed(AttestedQuantumAttempt),
    NoCheckpoint(DispatchedAttempt),
}

impl PendingQuantumInvocationSeal {
    pub(crate) fn begin(
        saver: QuiescentQuantumSaver,
        dispatch: DispatchedAttempt,
        observed_event_sequence: u64,
    ) -> Result<Self, QuantumRunError>;

    pub(crate) fn finish(
        &mut self,
    ) -> Result<SealedQuantumInvocation, QuantumRunError>;
}

impl WorkStore {
    pub(crate) async fn commit_quantum_invocation_seal(
        &self,
        pending: &mut PendingQuantumInvocationSeal,
    ) -> Result<(), QuantumRunError>;

    pub(crate) async fn resolve_quantum_invocation_seal(
        &self,
        pending: &mut PendingQuantumInvocationSeal,
    ) -> Result<(), QuantumRunError>;
}

impl PendingQuantumAttestation {
    pub(super) fn begin_quiescent(
        saver: QuiescentQuantumSaver,
        dispatch: DispatchedAttempt,
        observed_event_sequence: u64,
    ) -> Result<Self, QuantumRunError>;
}
```

`begin_quiescent` derives the current-output selection and enters attestation after the close phase.
It never calls `begin_attestation_close` and never closes the saver twice. `commit` changes Prepared
to either an inner caller-owned attestation or confirmed NoCheckpoint. `resolve` advances the same
state after an uncertain acknowledgement. Only `finish` extracts the dispatch or attested attempt,
and it succeeds once.

Completed and Paused require `Checkpointed`. Failed may be checkpointed or `NoCheckpoint`.
Cancellation closes the active saver after Quantum cancellation flush but creates no resumable
receipt. A successful graph without a committed root is `OutcomeUnknown`, never Completed.

The owner builds `RunOpts`. A client cannot provide it. The owner uses `Durability::Sync`, its
`RunControl`, Updates, Messages, and Tools stream modes with subgraphs enabled, and the attempt ID
as `run_id`. Resume enables strict resume and derives `checkpoint_id`, `checkpoint_ns`, and the full
checkpoint map only from the verified receipt held by the active saver. Start and Retry use
`Input::Value`. Resume uses `Input::Resume`. The canonical request digest covers the operation and
input bytes. The durable observation ledger does not copy the input bytes.

## Projection and bounded queue

The pure projector is exhaustive over Quantum Agent 0.0.1 `Event`:

- `Messages` retains only complete AI text. String and text content parts are accepted. Chunks,
  metadata, usage, tool calls, and arbitrary blocks are discarded. UTF-8 text is capped at 16 KiB.
- `Tools` retains only a SHA-256 call ID, optional bounded tool name, and Started, Finished, or
  Failed phase. Input, output, delta, and error message are discarded.
- `Interrupt` retains only a bounded count.
- `Sub` recursively applies the same rules without persisting the namespace or values.
- `Updates`, `Values`, `Checkpoint`, `Task`, `TaskResult`, and `Custom` are discarded.

The queue capacity is 128. The callback uses `try_send` and never awaits SQL. On `Full`, an atomic
gate records the first saturation and rejects later projections. The owner drains the accepted
prefix, durably commits `cancel_requested(observation_queue_saturated)`, and only then signals
`RunControl`. On `Closed`, it follows the same fail-closed path.

The owner is the sole ledger writer and holds at most one `PendingQuantumObservation`. It never
starts ordinal N+1 while N is indeterminate. A definite pre-commit absence returns the original
dispatch and begins persistence-failure cancellation. An indeterminate database failure retains the
pending authority and requests an emergency cooperative stop. It does not fabricate a terminal
state. Restart then classifies the dispatched attempt as outcome unknown if exact evidence cannot be
recovered.

If event-budget exhaustion or queue pressure commits after the runner has already returned, the
owner cannot claim that cancellation stopped the graph. It closes the saver and commits
`OutcomeUnknown`. It records `Cancelled` only when Quantum returns its cancellation result after the
durable cancel request and the owner proves saver quiescence.

## Graph stop evidence and exact order

After `invoke` returns, the runner first proves saver quiescence. The owner closes the projection
gate, drains the accepted FIFO prefix, then appends one internal `GraphStopped` observation. Its
outcome is a closed enum and contains no raw error. It distinguishes Completed, Paused,
FailedNoCheckpoint, FailedCheckpointed, and the bounded failure code.

The marker alone never blesses saver bytes. Completed, Paused, or FailedCheckpointed recovery also
requires one exact Unit 7 manifest whose attempt and `observed_event_sequence` match the stop marker.
The owner sequence is:

1. Attach the live runtime and compare the exact key.
2. Prepare the saver.
3. Claim the attempt.
4. Attach the live runtime again and compare the exact key.
5. Resolve the graph against the second binding.
6. Commit or resolve dispatch and activate one saver.
7. Run the graph while one ledger loop drains projected observations.
8. For explicit cancellation, close intake, drain, commit or resolve cancel, then signal control.
9. Await Quantum return, saver flush, and quiescence.
10. Close intake and drain every accepted observation.
11. Commit or resolve the typed GraphStopped marker for non-cancelled outcomes.
12. Seal and attest current saver outputs against that marker sequence.
13. Commit or resolve the exact terminal state.

Dropping request futures or handles changes none of these steps.

The process supervisor retains every owner `JoinHandle`. If an owner panics or its task is aborted,
the supervisor marks the invoker unavailable and starts the normal service shutdown. It never starts
a replacement owner in the same process because the lost task may have crossed an external-effect or
SQLite boundary. The next process uses the durable recovery table. It records OutcomeUnknown when no
stronger stop and manifest evidence exists.

## Schema v10

Add an immutable idempotency table without rewriting `quantum_run_events`:

```sql
CREATE TABLE quantum_observation_commits (
  run_id TEXT NOT NULL,
  attempt_id TEXT NOT NULL,
  ordinal INTEGER NOT NULL CHECK (ordinal BETWEEN 1 AND 4095),
  request_sha256 TEXT
    CHECK (request_sha256 IS NULL OR
      (length(request_sha256) = 64
       AND request_sha256 NOT GLOB '*[^0-9a-f]*')),
  event_sequence INTEGER NOT NULL CHECK (event_sequence BETWEEN 1 AND 4095),
  decision TEXT NOT NULL CHECK (decision IN
    ('recorded', 'cancel_requested', 'legacy_cancel_requested')),
  committed_at TEXT NOT NULL,
  PRIMARY KEY (run_id, attempt_id, ordinal),
  UNIQUE (run_id, event_sequence),
  FOREIGN KEY (run_id, attempt_id)
    REFERENCES quantum_run_attempts(run_id, id),
  FOREIGN KEY (run_id, event_sequence)
    REFERENCES quantum_run_events(run_id, sequence),
  CHECK ((decision = 'legacy_cancel_requested') = (request_sha256 IS NULL))
);
```

Add the attempt index plus no-update and no-delete triggers. A `recorded` row points to an
`observation` event whose canonical payload digest equals `request_sha256`. A new
`cancel_requested` row points to the reserved `event_budget_exhausted` event and retains the
attempted request digest for idempotency. `legacy_cancel_requested` represents only a v9 budget
event whose attempted observation bytes were never stored. A new commit cannot create that decision,
and a resolver cannot treat it as a replay of an in-memory pending observation.

The v9-to-v10 migration deterministically backfills every existing observation by attempt and event
sequence. The ordinal is the dense row number for that attempt, `request_sha256` is the existing
immutable event payload digest, `event_sequence` and `committed_at` are preserved, and the decision
is `recorded`. If the next event for that attempt is the one valid v9 `event_budget_exhausted`
closure, migration assigns the next ordinal, preserves its sequence and timestamp, stores a null
request digest, and uses `legacy_cancel_requested`. Before setting `user_version = 10`, verify the
canonical JSON digest, attempt ownership, dense ordinals, the exact allowed final budget event,
foreign keys, and exact DDL. Reject malformed history. Do not reject valid v9 observations or invent
the missing attempted bytes.

## Restart reconciliation

Startup holds the process lease, migrates and verifies schema v10, then reconciles abandoned
attempts before publishing the invoker.

- Claimed before dispatch closes as the existing failed-before-dispatch recovery and restores
  Retryable or the prior Paused receipt.
- Dispatched without a final stop marker becomes OutcomeUnknown. It is never invoked again.
- A Completed or Paused marker closes exactly only with one matching verified manifest.
- FailedCheckpointed closes exactly only with one matching verified manifest.
- If a marker requires a manifest and no manifest exists, the process crashed before attestation.
  Reconciliation records OutcomeUnknown. A partial or conflicting manifest is InvalidStoredState.
- FailedNoCheckpoint may close from its exact marker.
- CancelRequested without a committed terminal event becomes OutcomeUnknown. Cancellation is never
  inferred from a signal or task disappearance.
- A conflicting marker, manifest, ordinal, digest, or lifecycle tuple is InvalidStoredState and
  startup refuses to guess.

Reconciliation is idempotent. It compares current state before each mutation and never reconstructs
a lost in-memory claim token to re-run work.

## RED-first behavior tests

1. Observation COMMIT acknowledgement loss resolves to one event, one commit row, one revision, and
   one successor authority.
2. Pre-commit failure resolves absent with no row or event.
3. Same ordinal with different bytes is a conflict and never advances authority.
4. v9 with valid observations and a valid final budget-exhausted closure migrates byte-preservingly
   to dense verified v10 rows without inventing the missing request digest.
5. Orphan, gap, wrong attempt, wrong kind, and digest corruption fail reopen verification.
6. A real two-node graph runs only through the active official saver and reaches Completed.
7. Root and subgraph interrupt derive the exact current saver frontier and resume once without
   caller-supplied checkpoint coordinates.
8. Resume with no current output cannot re-attest predecessor bytes.
9. Success without a committed current root becomes OutcomeUnknown.
10. Projection canaries in tool input, output, delta, error, state, task, custom event, and message
    chunk never appear in the SQLite bytes or ledger.
11. FIFO projection order is exact across root and subgraph events.
12. Queue saturation never blocks the sink and durably records cancellation before node abort.
13. Operator cancellation is durable before `RunControl` and reaches Cancelled only after saver
    quiescence.
14. Cancelling observation, cancel, attestation, and terminal commit futures resolves exact state.
15. Dropping every client handle does not abort the owner.
16. Runtime authorization revoked before claim or between claim and dispatch produces no model/tool
    effect and closes the claim exactly.
17. A different binding digest or runtime generation cannot dispatch the stored run.
18. Restart cutpoints after claim, dispatch, observation, stop marker, attestation, cancel request,
    and terminal commit produce only the tabled exact state and never duplicate a tool effect.
19. The same request attaches. Conflicting request bytes reject without a second claim.
20. An owner panic makes the invoker unavailable, starts service shutdown, and never creates a
    replacement owner in the same process.

## Qualification

Linux qualification uses `scripts/dev-rust.sh --focused` for the new invocation suite, existing run
and saver suites, reconciliation tests, all-target Clippy, rustfmt, and then the full runtime package
test gate. The real-graph cases use compiled Quantum Agent 0.0.1 graphs, the exact live runtime test
boundary, and the official SQLite saver in the protected WorkStore file. Mocks and compile-only
results do not qualify invocation.

Native Windows runs the same invocation, run, saver, migration, cancellation, restart/reopen, path
security, and real graph cases against NTFS with Rust 1.100. It records the shared native target,
exit results, current executable/artifact, and C: headroom. WSL or cross-compilation does not prove
Windows handle, ACL, WAL/SHM, cancellation, or reopen behavior.

An independent architecture review gates RED implementation. After GREEN, independent correctness
and no-comments reviews gate Entire publication and a ready PR. Client UI verification is deferred
because this unit adds no route or rendered screen.

## Rejected alternatives

- Blocking the synchronous event sink on SQLite, using `blocking_send`, or using an unbounded queue.
- Dropping projections on pressure while allowing the graph to complete.
- One SQL task per event or cloning the dispatch capability.
- Writing events only after invocation or deriving the checkpoint from stream payloads.
- Exposing `Saver`, `RunOpts`, or `RunControl` to adapters.
- Treating client disconnect as cancellation or signalling ordinary cancellation before its durable
  transition.
- Seeding a resume attempt's final frontier from predecessor selection.
- Completing from a stop marker without exact quiescence and, where required, an exact manifest.
- Persisting raw tool data, state snapshots, token chunks, or Quantum failure display strings.
- Retaining the old by-value observation/cancellation APIs beside the safe contract.
- Automatically retrying a dispatched attempt after process restart.

## Principles that changed the design

- Foundational Thinking separated graph, ledger, and callback ownership before logic was added.
- Redesign From First Principles changed observation, cancel, saver seal, terminal, and restart
  boundaries together instead of wrapping the unsafe append API.
- Model the Domain created typed pending capabilities, durable outcomes, and quiescent saver state.
- Boundary Discipline put live OpenShell authorization and raw Quantum event projection at the two
  external boundaries.
- Type System Discipline made pre-quiescent attestation and caller-chosen checkpoint selection
  unrepresentable.
- Make Operations Idempotent required v10 commit keys, deterministic v9 backfill, and exact restart
  reconciliation.
- Separate Before Serializing Shared State gave the ledger one writer because it is genuinely one
  ordered object while isolating the graph and callback actors.
- Test Behavior, Not Implementation requires public invocation, durable readback, real graph/saver,
  live authorization, and crash-cutpoint assertions.
- Sequence Work into Verifiable Units requires migration and authority RED commits before graph
  invocation, followed by Linux, native Windows, and independent review.
- Prove It Works rejects mocks, compilation, and hosted checks as substitutes for the real artifact.

## Linux qualification checkpoint

Exact head `48e63b4b26e935af3698f1208e9fe882ab6335f1` passed the focused production
composition, detached invocation owner, acknowledgement-loss recovery, exact Work sandbox scope,
model configuration, and work-server shutdown gates. The cold parallel composition gate initially
timed out only when its two graph tests used Tokio's single-thread test runtime; matching the
production multi-thread runtime removed the starvation without increasing the timeout.

The first full all-target run exposed two historical-schema fixtures that claimed v5 or v6 while
retaining the new v10 observation table. The corrected fixtures now remove post-version objects,
expect schema v10, verify the new table is empty after migration, and use v11 for the future-schema
rejection case. The final all-target run passed 749 tests, ignored 25 explicitly environment-gated
live cases, and failed none. All-target Clippy with warnings denied, rustfmt, `git diff --check`,
source inventory, group revisions, and graph pin `7124d329e5613d7752b17c6aa8385821369b5cb4371938a2945e5a21153d0a43`
also passed. Independent no-comments review passed on the exact head after deleting one redundant
module comment and replacing a dead closed-run payload with a unit terminal resolution plus durable
readback.

## Live OpenShell qualification checkpoint

The retained OpenShell 0.1.12 gateway and Docker driver passed the existing managed-daemon
reattachment gate against the digest-pinned current-source sandbox image. It preserved one daemon
identity across the second attachment and removed its owned sandbox and workspace.

The new production invocation gate started the real `work_server` with a loopback
OpenAI-compatible model fixture. The server admitted one live OpenShell binding, invoked the
canonical Work graph through the production HTTP route, supplied the model with the approved chat
input and a nonempty production tool catalog, and completed after one model request. Durable readback
contained `attempt_claimed`, `attempt_dispatched`, `observation`, and `attempt_completed`; cleanup
by the test harness left zero owned OpenShell resources. The exact ignored test passed 1/1 in 10.30 seconds, the
existing non-live reconciliation suite passed 7/7 with five live gates explicitly ignored, and
focused Clippy with warnings denied, rustfmt, and `git diff --check` passed.

## Native Windows qualification checkpoint

The shared native target was
`C:\Users\catow\AppData\Local\decepticon-quantum-target` with Rust/Cargo 1.100.1.
The production composition gate passed 5/5. The invocation owner passed 18/18, durable run,
migration, cancellation, acknowledgement-loss, reopen, and real-graph cases passed 66/66, the
Windows private-path/ACL/hard-link suite passed 5/5, and non-live execution reconciliation passed
7/7 with three OpenShell live gates explicitly ignored on Windows. All-target native Windows
Clippy with `-D warnings` passed.

The first reconciliation link failed with `LNK1318 FILE_SYSTEM(3)` after the package-per-target
test build reduced C: from 5,845,188,608 bytes free to 111,362,048 bytes. It was not treated as a
code failure. Under both build and cleanup locks, the recovery removed only generated incremental
compiler state, an incomplete link directory, and package-binary side effects that had retained
same-target replacement generations. Source, shared dependencies, and the current verified test
artifacts remained. The exact retry used `CARGO_INCREMENTAL=0`, passed 7/7, and the same setting
kept the native Clippy gate bounded. The cleanup and byte measurements are recorded in
`~/.local/state/storage-maintenance/decepticon-unit8-windows-cleanup-20261222.md`.

Retained evidence artifacts are:

- Unit 8 test library `5867cfe8704e94e7`, SHA-256
  `9E11747F2CA8CA93EC8D5B4965C700151B00F94EB1F2A42749C0A08126136D7A`.
- Windows private-path test `cad98b5c01bdf088`, SHA-256
  `F3751279A471824927B8819E8CC5874AF860B825FAC7F6F57A1C05788DAE4D87`.
- Reconciliation test `725c0e4301107526`, SHA-256
  `6DBC51E742E5E7CC9D68150209B25A57B93EB0F06E9A54DFE959A0766F0B5399`.

Post-Clippy C: readback was 6,996,045,824 bytes free. Two unrelated tracked skill-file
deletions appeared while native verification was running. Their deletion diff is preserved in
stash `8d4d07d5a184ffb9abbaf480edf62125e658f924`; no Rust build or build-script deletion path was
found, and both files were restored from the exact HEAD before publication work continued. The
deletions are excluded from this unit.

Independent correctness and final no-comments reviews, Entire publication, the ready PR, guarded
merge, mechanical history PR, and fresh-main verification remain open.

## Root interrupt correction

Independent correctness review held head `1af6eb9b` because Quantum Agent 0.0.1 emits a root
`Event::Interrupt` and then suppresses the corresponding `Fail::Interrupt` into `Ok(())`.
`finish_graph_invocation` therefore sealed a resumable checkpoint as `Completed`. The RED commit
`50c83b55` drove a real compiled interrupt through the official saver and durable terminal path. It
failed with `root interrupt did not produce a paused invocation`.

The saver boundary now preserves an observed root or nested interrupt when the upstream result is
`Ok(())`. It leaves other graph failures unchanged. The focused RED passed 1/1 after the fix. The
production `QuantumInvoker` test passed root and nested interrupt cases with injected pause-terminal
acknowledgement loss, process reopen, exact paused replay without a second graph resolution, one
resume, and durable `interrupted` then `completed` stop outcomes. The invocation module passed
19/19.

The three native artifact paths listed in the previous checkpoint were absent when the independent
review checked them. They are superseded evidence, not retained artifacts. The current publication
head must produce and hash replacement Windows artifacts after it is reconciled with the latest
remote `main`.

## Post-rebase publication-head qualification

Head `6f230f0edc850a420a0161f9a7fa8b278720ab08` is based on current `origin/main`
`224c7cbfec0a271210ebfe9f03a0cdab9dc34187`. The branch is zero commits behind and 43 commits
ahead. Focused root-interrupt and durable-resume tests passed, the invocation module passed 19/19,
the Work production composition passed 5/5, the complete Linux package gate passed, all-target
Linux Clippy passed with warnings denied, and rustfmt plus `git diff --check` passed.

The production live OpenShell gate passed 1/1 against the retained 0.1.12 gateway and the
digest-pinned sandbox image. It created and attached the admitted Work sandbox, invoked the
canonical production graph, committed four durable lifecycle and observation events, and removed
all harness-owned OpenShell resources.

Native Windows Rust 1.100.1 MSVC rebuilt the exact head from the repository lockfile with one job,
incremental compilation disabled, and debug information disabled. The exact gates passed:

- Work production composition 5/5.
- Quantum invocation 19/19.
- Quantum run, saver, migration, cancellation, acknowledgement-loss, reopen, root interrupt, and
  real-graph cases 68/68.
- Windows private path, ACL, and hard-link cases 5/5.
- Non-live execution reconciliation 7/7 with three live OpenShell cases ignored on Windows.
- All-target Clippy with `-D warnings`.

The retained current-head artifacts are under
`/home/catow/research/decepticon-rust-performance-20261220/artifacts/unit8-windows-post-rebase/`:

- test library `08099d349907d792`, SHA-256
  `1B8DFD5A992662DACB2A0DCE2DAF86681E710B062B4F09A153F1DD699384C67F`;
- Windows private-path test `6d122902b56d0ac8`, SHA-256
  `7951F4B3E09514305550DD1288637F648CF0EBC09879D8504034FF565A314FFD`;
- reconciliation test `c73ffac13eff16d1`, SHA-256
  `14A4464C7190EAAF5F204CCB727160BAA40B7022DB1B5E023034A42E125F7CC2`.

A diagnostic full native Windows library run passed 574 tests, failed 15, and ignored 14 declared
environment-dependent tests. Every Unit 8 test in that executable passed. The failures are in
unchanged Windows path, event-log, reference, RoE, reconciliation, summarization, and skill-audit
code. Issue #1747 records the exact failures and acceptance criteria. The run also reproduced
Windows Defender removing two tracked offensive-skill files through the WSL UNC path. Both files
were restored from the exact head and rehashed after all native processes stopped.

The cleanup receipt is
`~/.local/state/storage-maintenance/decepticon-unit8-windows-cleanup-post-rebase-20261222.md`.
It records the low-disk failure, exact target retirement, two individual compression passes, and
actual recovered bytes. The three verified executables remain in WSL evidence. The generated
Windows target was removed after verification, which recovered 1,839,091,712 actual C: bytes and
left 6,526,054,400 bytes free.

Independent correctness and no-comments reviews, Entire publication, the ready PR, guarded merge,
mechanical history, stale-draft disposition, and fresh-main verification remain open. The five
whole-product exit conditions remain incomplete.
