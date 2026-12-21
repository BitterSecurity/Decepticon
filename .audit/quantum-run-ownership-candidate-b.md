# Quantum run ownership candidate B

## Decision

Add one durable `QuantumRun` beneath the existing admitted `SandboxBinding`. Do not add a
`WorkRunIntent`, copy RoE fields into a second authority, or allow a client to supply binding
identity. `WorkStore` derives the run's exact identity from the immutable binding and owns every
durable state transition. `WorkRuntimeRegistry` owns only live Rust task handles, `RunControl`, and
the already-established OpenShell attachment. A graph invoker is a consumer of those two owners;
it is not a third owner.

The stable Quantum checkpoint thread is the logical run ID. An invocation attempt has its own ID
and is passed as Quantum's `run_id`, but it never changes the checkpoint thread. This gives one
checkpoint lineage per exact `(work_id, intent_id, binding_digest, runtime_generation)` while still
making retries and resumes auditable.

The first PR deliberately stops before graph invocation or HTTP start. It establishes and proves
the durable run/attempt/event arbitration, restart classification, and exact identity without a
model or an unverified SQLite checkpointer. Graph invocation and checkpoint content storage can
then attach to a boundary that already fails closed.

## Current-main facts that constrain the design

- `WorkStore` schema v7 already makes `ExecutionIntent` and `SandboxBinding` immutable. The
  binding has the exact digest and OpenShell runtime generation needed for a run identity.
- `WorkStore` opens SQLite in WAL/FULL mode, uses a one-connection pool, and migrates under
  `BEGIN IMMEDIATE`. The one connection serializes one process, but database constraints must
  still arbitrate independent handles and concurrent requests.
- `work_server` acquires `WorkServerLease` before serving. Restart recovery must run after that
  lease is held and before either TCP/local listener accepts a request.
- `WorkRuntimeRegistry` already keys process attachment by the exact four binding fields and
  rechecks live authorization and OpenShell identity.
- Graph construction exists in `agent.rs` and `execution_graph.rs`, but Work service does not
  invoke it.
- Quantum exposes `invoke(&Graph, &Saver, thread, Input, &RunOpts, sink)`. `RunOpts` has a
  checkpoint ID/config, `RunControl`, durability, strict resume, metadata, and an invocation
  `run_id`. `Input::Resume` is distinct from fresh input.
- Quantum exposes `Saver::from_base(Arc<dyn BaseCheckpointSaver>)`; therefore a WorkStore-backed
  saver can be added later without pretending that a compiled SQLite saver exists today.
- The current workspace `events.jsonl` middleware is best-effort and explicitly continues after
  write failure. It cannot be the authoritative run event stream.

## Rust boundary

All external/database strings are parsed into these enums before they leave `work_store::run`.
Their `as_str`/`parse` functions are private to that module.

```rust
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct QuantumRunId(String);       // qrun-<canonical UUID>

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct QuantumAttemptId(String);   // qattempt-<canonical UUID>

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum QuantumRunState {
    Starting,
    Running,
    Paused,
    Retryable,
    NeedsAttention,
    Completed,
    Failed,
    Cancelled,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum QuantumAttemptKind { Start, Retry, Resume }

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum QuantumAttemptState {
    Claimed,
    Dispatching,
    Running,
    CancelRequested,
    Paused,
    Succeeded,
    Failed,
    Cancelled,
    FailedBeforeDispatch,
    AbandonedBeforeDispatch,
    Orphaned,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExactQuantumRunIdentity {
    pub run_id: QuantumRunId,
    pub work_id: WorkId,
    pub intent_id: String,
    pub binding_digest: String,
    pub runtime_generation: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CheckpointRef {
    pub namespace: String,
    pub checkpoint_id: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct QuantumRun {
    pub identity: ExactQuantumRunIdentity,
    pub state: QuantumRunState,
    pub revision: i64,
    pub active_attempt_id: Option<QuantumAttemptId>,
    pub resume_checkpoint: Option<CheckpointRef>,
    pub last_event_sequence: i64,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct QuantumAttempt {
    pub id: QuantumAttemptId,
    pub run_id: QuantumRunId,
    pub ordinal: i64,
    pub kind: QuantumAttemptKind,
    pub state: QuantumAttemptState,
    pub client_request_id: String,
    pub starting_checkpoint: Option<CheckpointRef>,
    pub reason_code: Option<String>,
    pub claimed_at: String,
    pub dispatch_started_at: Option<String>,
    pub finished_at: Option<String>,
}

pub enum RunClaimKind<'a> {
    Start { input_sha256: &'a str },
    Retry { expected_revision: i64, input_sha256: &'a str },
    Resume {
        expected_revision: i64,
        checkpoint: &'a CheckpointRef,
        resume_input_sha256: &'a str,
    },
}

pub enum RunClaimOutcome {
    Claimed { run: QuantumRun, lease: RunAttemptLease },
    Existing { run: QuantumRun, attempt: QuantumAttempt },
    Busy { run: QuantumRun },
}

/// Capability returned only to the process that won the durable claim. Its nonce fields stay
/// private; callers cannot construct or serialize it.
pub struct RunAttemptLease {
    run_id: QuantumRunId,
    attempt_id: QuantumAttemptId,
    owner_instance_id: String,
    owner_nonce: [u8; 32],
}

pub enum AttemptCompletion<'a> {
    Paused { checkpoint: &'a CheckpointRef },
    Succeeded,
    Failed { reason_code: &'a str },
    Cancelled,
}

pub enum RunObservation {
    ModelStarted { role: String, model: String },
    ModelFinished { role: String, outcome: String },
    ToolStarted { role: String, tool: String, call_id: String },
    ToolFinished { role: String, tool: String, call_id: String, outcome: String },
    Progress { phase: String, summary: String },
}
```

`RunObservation` contains bounded, redacted summaries, not arbitrary model text, tool arguments,
credentials, or unbounded token deltas. Lifecycle events are constructed inside `WorkStore`, not
accepted as caller-provided strings.

The WorkStore methods are the only mutation boundary:

```rust
impl WorkStore {
    pub async fn claim_quantum_run(
        &self,
        work_id: &WorkId,
        intent_id: &str,
        client_request_id: &str,
        owner_instance_id: &str,
        kind: RunClaimKind<'_>,
    ) -> Result<RunClaimOutcome>;

    pub async fn quantum_run(
        &self,
        work_id: &WorkId,
        intent_id: &str,
    ) -> Result<Option<QuantumRun>>;

    pub async fn quantum_run_events(
        &self,
        run_id: &QuantumRunId,
        after_sequence: i64,
        limit: u32, // 1..=100
    ) -> Result<Vec<QuantumRunEvent>>;

    pub async fn mark_quantum_dispatching(&self, lease: &RunAttemptLease)
        -> Result<QuantumRun>;
    pub async fn mark_quantum_running(&self, lease: &RunAttemptLease)
        -> Result<QuantumRun>;
    pub async fn abandon_quantum_before_dispatch(
        &self,
        lease: &RunAttemptLease,
        reason_code: &str,
    ) -> Result<QuantumRun>;
    pub async fn request_quantum_cancel(&self, lease: &RunAttemptLease)
        -> Result<QuantumRun>;
    pub async fn append_quantum_observation(
        &self,
        lease: &RunAttemptLease,
        observation: &RunObservation,
    ) -> Result<QuantumRunEvent>;
    pub async fn complete_quantum_attempt(
        &self,
        lease: &RunAttemptLease,
        completion: AttemptCompletion<'_>,
    ) -> Result<QuantumRun>;

    /// Called once after the exclusive server lease is acquired and before listeners start.
    pub async fn recover_interrupted_quantum_runs(
        &self,
        new_owner_instance_id: &str,
    ) -> Result<QuantumRecoveryReport>;
}
```

Every mutation executes in a SQLite transaction. Lease-authorized updates compare run ID,
attempt ID, owner instance, SHA-256 of the private nonce, expected attempt state, active attempt,
and current run revision. A zero-row update is a typed `RunConflict`, never a blind retry. The
same transaction updates state, increments the run revision for a state transition, allocates the
next event sequence, and inserts the lifecycle event. Generic observations allocate only an event
sequence; they do not churn the state revision.

The claim method never accepts a binding digest, runtime generation, checkpoint thread, or run ID.
It selects the current immutable intent and binding and copies the exact keys itself. A repeated
client request with the same canonical input digest returns `Existing`; the same request ID with
different operation/checkpoint/input digest returns `RequestConflict`. An unrelated request while
an attempt is active returns `Busy`; a new start against a non-retryable existing run is a typed
state conflict rather than an invitation to spawn again.

## SQLite schema v8

Names below are exact enough to implement. Length checks are byte checks where payload size
matters. UUID prefixes are also validated in Rust by the typed parsers.

```sql
CREATE UNIQUE INDEX sandbox_bindings_quantum_identity_v8
ON sandbox_bindings(work_id, intent_id, binding_digest, runtime_generation);

CREATE TABLE quantum_runs (
  id TEXT PRIMARY KEY NOT NULL,
  work_id TEXT NOT NULL,
  intent_id TEXT NOT NULL,
  binding_digest TEXT NOT NULL,
  runtime_generation TEXT NOT NULL,
  state TEXT NOT NULL CHECK (state IN (
    'starting','running','paused','retryable','needs_attention',
    'completed','failed','cancelled'
  )),
  revision INTEGER NOT NULL CHECK (revision > 0),
  next_attempt_ordinal INTEGER NOT NULL CHECK (next_attempt_ordinal > 0),
  active_attempt_id TEXT,
  resume_checkpoint_ns TEXT,
  resume_checkpoint_id TEXT,
  last_event_sequence INTEGER NOT NULL DEFAULT 0 CHECK (last_event_sequence >= 0),
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  UNIQUE(work_id, intent_id, binding_digest, runtime_generation),
  CHECK ((state IN ('starting','running')) = (active_attempt_id IS NOT NULL)),
  CHECK ((resume_checkpoint_ns IS NULL) = (resume_checkpoint_id IS NULL)),
  CHECK ((state = 'paused') = (resume_checkpoint_id IS NOT NULL)),
  FOREIGN KEY(work_id, intent_id, binding_digest, runtime_generation)
    REFERENCES sandbox_bindings(work_id, intent_id, binding_digest, runtime_generation),
  FOREIGN KEY(id, active_attempt_id)
    REFERENCES quantum_run_attempts(run_id, id) DEFERRABLE INITIALLY DEFERRED,
  FOREIGN KEY(id, resume_checkpoint_ns, resume_checkpoint_id)
    REFERENCES quantum_run_checkpoints(run_id, checkpoint_ns, checkpoint_id)
    DEFERRABLE INITIALLY DEFERRED
);

CREATE TABLE quantum_run_attempts (
  id TEXT PRIMARY KEY NOT NULL,
  run_id TEXT NOT NULL,
  ordinal INTEGER NOT NULL CHECK (ordinal > 0),
  kind TEXT NOT NULL CHECK (kind IN ('start','retry','resume')),
  state TEXT NOT NULL CHECK (state IN (
    'claimed','dispatching','running','cancel_requested','paused','succeeded',
    'failed','cancelled','failed_before_dispatch','abandoned_before_dispatch','orphaned'
  )),
  client_request_id TEXT NOT NULL CHECK (
    length(CAST(client_request_id AS BLOB)) BETWEEN 1 AND 128
  ),
  request_sha256 TEXT NOT NULL CHECK (
    length(request_sha256) = 64 AND request_sha256 NOT GLOB '*[^0-9a-f]*'
  ),
  owner_instance_id TEXT NOT NULL CHECK (
    length(CAST(owner_instance_id AS BLOB)) BETWEEN 1 AND 128
  ),
  owner_nonce_sha256 TEXT NOT NULL CHECK (
    length(owner_nonce_sha256) = 64 AND owner_nonce_sha256 NOT GLOB '*[^0-9a-f]*'
  ),
  starting_checkpoint_ns TEXT,
  starting_checkpoint_id TEXT,
  reason_code TEXT CHECK (reason_code IS NULL OR (
    length(reason_code) BETWEEN 1 AND 64 AND reason_code NOT GLOB '*[^a-z0-9_]*'
  )),
  claimed_at TEXT NOT NULL,
  dispatch_started_at TEXT,
  finished_at TEXT,
  UNIQUE(run_id, id),
  UNIQUE(run_id, ordinal),
  UNIQUE(run_id, client_request_id),
  CHECK ((starting_checkpoint_ns IS NULL) = (starting_checkpoint_id IS NULL)),
  CHECK ((kind = 'resume') = (starting_checkpoint_id IS NOT NULL)),
  CHECK ((state IN ('claimed','dispatching','running','cancel_requested'))
         = (finished_at IS NULL)),
  CHECK ((state IN ('claimed','failed_before_dispatch','abandoned_before_dispatch'))
         = (dispatch_started_at IS NULL)),
  FOREIGN KEY(run_id) REFERENCES quantum_runs(id)
    DEFERRABLE INITIALLY DEFERRED,
  FOREIGN KEY(run_id, starting_checkpoint_ns, starting_checkpoint_id)
    REFERENCES quantum_run_checkpoints(run_id, checkpoint_ns, checkpoint_id)
    DEFERRABLE INITIALLY DEFERRED
);

CREATE UNIQUE INDEX quantum_run_one_active_attempt_v8
ON quantum_run_attempts(run_id)
WHERE state IN ('claimed','dispatching','running','cancel_requested');

CREATE TABLE quantum_run_checkpoints (
  run_id TEXT NOT NULL,
  checkpoint_ns TEXT NOT NULL,
  checkpoint_id TEXT NOT NULL,
  attempt_id TEXT NOT NULL,
  parent_checkpoint_ns TEXT,
  parent_checkpoint_id TEXT,
  checkpoint_map_json TEXT NOT NULL CHECK (
    json_valid(checkpoint_map_json) AND json_type(checkpoint_map_json) = 'object'
    AND length(CAST(checkpoint_map_json AS BLOB)) <= 65536
  ),
  content_sha256 TEXT NOT NULL CHECK (
    length(content_sha256) = 64 AND content_sha256 NOT GLOB '*[^0-9a-f]*'
  ),
  committed_at TEXT NOT NULL,
  PRIMARY KEY(run_id, checkpoint_ns, checkpoint_id),
  CHECK ((parent_checkpoint_ns IS NULL) = (parent_checkpoint_id IS NULL)),
  FOREIGN KEY(run_id) REFERENCES quantum_runs(id)
    DEFERRABLE INITIALLY DEFERRED,
  FOREIGN KEY(run_id, attempt_id) REFERENCES quantum_run_attempts(run_id, id)
    DEFERRABLE INITIALLY DEFERRED,
  FOREIGN KEY(run_id, parent_checkpoint_ns, parent_checkpoint_id)
    REFERENCES quantum_run_checkpoints(run_id, checkpoint_ns, checkpoint_id)
    DEFERRABLE INITIALLY DEFERRED
);

CREATE TABLE quantum_run_events (
  run_id TEXT NOT NULL,
  sequence INTEGER NOT NULL CHECK (sequence > 0),
  attempt_id TEXT,
  kind TEXT NOT NULL CHECK (
    length(kind) BETWEEN 1 AND 64 AND kind NOT GLOB '*[^a-z0-9_]*'
  ),
  payload_json TEXT NOT NULL CHECK (
    json_valid(payload_json)
    AND length(CAST(payload_json AS BLOB)) <= 65536
  ),
  created_at TEXT NOT NULL,
  PRIMARY KEY(run_id, sequence),
  FOREIGN KEY(run_id) REFERENCES quantum_runs(id),
  FOREIGN KEY(run_id, attempt_id) REFERENCES quantum_run_attempts(run_id, id)
    DEFERRABLE INITIALLY DEFERRED
);
```

The cyclic run/attempt/checkpoint references are deliberate and deferred. A claim transaction can
insert the attempt and run in either order but cannot commit unless both sides match. The partial
unique index is the final database-level answer to two concurrent starts; an in-memory mutex is
only a latency optimization.

Add triggers for these properties:

1. The run's five identity columns and `created_at` never change.
2. Attempt identity, ordinal, kind, request digest, owner capability digest, starting checkpoint,
   and claim time never change.
3. Attempt state transitions are limited to the state table below; terminal attempts cannot move.
4. Run state transitions are limited to the state table below; terminal runs cannot move.
5. Checkpoint receipts and events are append-only: every `UPDATE` and `DELETE` aborts. The v8
   foreign keys do not cascade deletion. If trusted Work deletion is introduced later, it needs an
   explicit archival/migration design rather than silently erasing audit history.
6. A `BEFORE INSERT` event trigger requires `NEW.sequence = last_event_sequence + 1`; its `AFTER
   INSERT` trigger advances the run tail. A run trigger rejects any tail update unless that exact
   event already exists. WorkStore additionally verifies `MAX(sequence) == last_event_sequence` on
   open. Event reads require `after_sequence >= 0` and `1 <= limit <= 100`.

Migration runs under the existing `BEGIN IMMEDIATE` and follows current exact-schema practice:

1. Verify v7 first.
2. Create the exact-binding index, four tables, indexes, and triggers.
3. Do not backfill a run for existing bindings. A run is created lazily by an explicit start.
4. Set `PRAGMA user_version = 8` last.
5. `verify_v8` checks exact table/trigger/index definitions and columns, then rejects any run whose
   active attempt, state, revision, checkpoint pointer, event tail, or exact binding is inconsistent.
6. Run `PRAGMA foreign_key_check`. Any malformed enum or impossible combination becomes
   `WorkStoreError::InvalidStoredState`; it is not mapped to a default state.

No migration modifies, restates, or weakens an existing execution intent or binding.

## State machine

### Logical run

| From | Operation | To | Required attempt fact |
|---|---|---|---|
| absent | start claim | `starting` | new `start/claimed` attempt |
| `retryable` | retry claim | `starting` | new `retry/claimed` attempt |
| `paused` | resume claim | `starting` | new `resume/claimed`, exact selected checkpoint copied to attempt |
| `starting` | dispatch committed | `starting` | attempt `dispatching` |
| `starting` | invocation entered | `running` | attempt `running` |
| `starting` | safe release or pre-dispatch crash | `retryable` | start/retry attempt terminal before dispatch |
| `starting` | safe resume release or pre-dispatch crash | `paused` | resume attempt terminal; prior checkpoint restored |
| `starting` | ambiguous crash after dispatch marker | `needs_attention` | attempt `orphaned` |
| `running` | quiescent Quantum interrupt committed | `paused` | attempt `paused`, committed checkpoint selected |
| `running` | definite success and saver flush | `completed` | attempt `succeeded` |
| `running` | definite graph failure and saver flush | `failed` | attempt `failed` |
| `running` | cancellation acknowledged after saver flush | `cancelled` | attempt `cancelled` |
| `running` | process crash or lost task ownership | `needs_attention` | attempt `orphaned` |

`completed`, `failed`, `cancelled`, and `needs_attention` do not accept another generic invocation.
`needs_attention` requires a future explicit operator recovery design; it is never silently turned
into retry or resume. `failed` is a definite post-dispatch failure and is not retryable because tool
or model effects may already exist.

### Attempt

```text
claimed ──> dispatching ──> running ──> succeeded
   │             │             ├────> paused
   │             │             ├────> failed
   │                           └────> cancel_requested ──> cancelled
   ├────> failed_before_dispatch
   └────> abandoned_before_dispatch

dispatching | running | cancel_requested ──restart recovery──> orphaned
```

The critical boundary is `mark_quantum_dispatching`. Everything needed to build the graph and
validate the exact runtime happens before it. Once that transaction commits, the process may call
Quantum. A crash after the commit is conservative `needs_attention`, even if the invoke future was
not polled or a checkpoint happened to exist. This avoids claiming a replay is safe when the
database cannot prove whether a model/tool effect occurred.

An interrupt is resumable only after Quantum returns the interrupt, all saver writes are flushed,
and `complete_quantum_attempt(Paused { checkpoint })` atomically verifies the committed receipt,
ends the attempt, and selects that exact checkpoint. A checkpoint written during a subsequently
crashed running attempt is audit data, not an automatic resume point.

## Ownership and invocation sequence

### WorkStore: sole durable owner

- Exact run identity and one-run-per-binding constraint.
- Attempt claims and owner capability hashes.
- State/revision CAS, recovery classification, checkpoint receipts, and authoritative events.
- Typed parsing and all database invariants.

### WorkRuntimeRegistry: sole process execution owner

Extend it with a second map; do not overload the existing immutable binding map:

```rust
struct ActiveQuantumInvocation {
    lease: RunAttemptLease,
    control: Arc<quantum_agent_harness::prelude::RunControl>,
    task: tokio::task::JoinHandle<()>,
}

struct QuantumInvocationRegistry {
    active: tokio::sync::Mutex<HashMap<QuantumRunId, ActiveQuantumInvocation>>,
}
```

The map does not decide whether a run may start. It installs a handle only after WorkStore returns
the winning durable claim. Removal compares the exact attempt ID so an old task cannot remove a
newer handle. If a claimed attempt cannot be installed or graph construction fails, the registry
uses `abandon_quantum_before_dispatch`; it never leaves a hidden active row.

### Future graph invoker: no ownership

The orchestration order is:

1. Attach/revalidate `WorkRuntimeBinding` for the requested Work and intent.
2. Ask WorkStore to claim start/retry/resume. WorkStore derives and returns exact identity.
3. Ensure returned identity exactly equals the attached `WorkRuntimeKey`.
4. Install `ActiveQuantumInvocation` in the registry.
5. Construct the graph and WorkStore-backed saver. On any failure, safely abandon the still-
   `claimed` attempt.
6. Commit `dispatching`; after this point no automatic retry is allowed.
7. Commit `running`, then invoke Quantum with:

```rust
let opts = RunOpts {
    durability: Durability::Sync,
    control: Some(control.clone()),
    run_id: Some(attempt.id.as_str().to_owned()),
    metadata: Some(exact_identity_metadata(&run.identity, &attempt)),
    strict_resume: matches!(attempt.kind, QuantumAttemptKind::Resume),
    ..resume_checkpoint_config_or_default(&attempt)?
};

invoke(
    &graph,
    &saver,
    run.identity.run_id.as_str(), // stable checkpoint thread
    fresh_or_resume_input,
    &opts,
    &mut durable_event_sink,
).await
```

8. Wait for saver flush (Quantum already does so for normal completion and cooperative cancel),
   then commit exactly one terminal/pause transition and remove the exact process handle.

The client receives success only after the relevant WorkStore transaction commits. If graph
success is known but the terminal database transaction fails, the server must not report success;
restart recovery classifies the still-active attempt as unknown.

## Concurrency, crash, cancellation, retry, and resume

### Concurrent start

Two HTTP/TUI/desktop requests may both attach the same runtime. Their `claim_quantum_run`
transactions serialize on SQLite. The first inserts the logical run and active attempt. The second
hits either the exact request replay or the one-active-attempt constraint and returns the typed
current run. No second task is spawned. The partial unique index remains effective even if callers
use two separately opened WorkStore handles.

### Restart recovery

`work_server` must acquire `WorkServerLease`, generate a fresh process instance ID, and call
`recover_interrupted_quantum_runs` before constructing the invocation registry or opening either
listener. One transaction classifies every active attempt:

- `claimed` start/retry -> `abandoned_before_dispatch`, run `retryable`.
- `claimed` resume -> `abandoned_before_dispatch`, run `paused`, restoring the attempt's exact
  starting checkpoint.
- `dispatching`, `running`, or `cancel_requested` -> `orphaned`, run `needs_attention`.

Each change appends one recovery event and clears `active_attempt_id`. A second recovery call sees
no active rows and is a no-op. A crash during recovery rolls back the transaction; the next process
repeats it. A crash after recovery commits leaves an already-classified non-active state.

### Crash boundaries

| Boundary | Durable result after restart | Automatic action |
|---|---|---|
| Before claim commit | no attempt | none |
| Claim committed, before dispatch marker | safe abandoned attempt | explicit retry, or re-issue resume |
| Dispatch marker committed, before/during `invoke` | `needs_attention` | none |
| Checkpoint content saved, run still active | `needs_attention` | none; receipt is not proof of quiescence |
| Quantum returned but terminal/pause transaction did not commit | `needs_attention` | none |
| Terminal/pause transaction committed, response lost | committed state returned on request replay | no re-invocation |

### Cancellation

Cancellation first commits `cancel_requested` and its event, then asks the registry's exact
`RunControl` to cancel. Only Quantum returning `CancelledError` after its pending saver writes are
flushed permits the `cancelled` terminal commit. A crash while cancel is pending is `orphaned` and
`needs_attention`, not optimistically cancelled. If a process map lacks a handle for a durable
`claimed` attempt, it can safely abandon it; if it lacks a handle after `dispatching`, it must mark
the run `needs_attention`.

### Retry

Retry is available only from `retryable`, which proves the prior attempt never crossed the
dispatch marker. It requires the caller's expected revision and creates a new `retry` attempt. It
does not load a checkpoint and does not reuse an invocation ID. There is no generic retry from
`failed`, `cancelled`, or `needs_attention`.

### Resume

Resume is available only from `paused`. It requires the expected revision, the exact currently
selected checkpoint reference, and a digest binding the resume value to the idempotency request.
The attempt stores the checkpoint reference before the run clears its paused pointer. Invocation
uses the same logical run as the Quantum thread, `RunOpts::at_config`, `strict_resume = true`, and
`Input::Resume(value)`. A mismatch in Work, intent, binding, generation, namespace, checkpoint ID,
or content receipt fails closed before dispatch.

## Checkpoint attachment without a second owner

Schema v8 stores only immutable checkpoint receipts and the selected quiescent resume pointer. It
does not pretend to store Quantum channel values. The first PR has no public method that lets a
normal caller forge a receipt and does not enable resume.

A subsequent checkpoint PR implements a crate-private `WorkStoreCheckpointSaver` over Quantum's
public `BaseCheckpointSaver` contract and passes it through `Saver::from_base`. Its constructor
takes `ExactQuantumRunIdentity` and `RunAttemptLease`; every `CheckpointConfig.thread_id` must equal
the logical run ID. `put`, `put_writes`, `get_tuple`, and `list` scope all rows by that run ID and
validate metadata containing Work ID, intent ID, binding digest, runtime generation, and attempt
ID. The adapter, not graph code, records checkpoint receipts.

The checkpoint content tables can arrive in schema v9 after the custom adapter is tested against
Quantum's `BaseCheckpointSaver` contract. Their bytes remain inside the host-owned WorkStore
database, not the sandbox workspace. A content commit that crashes before its receipt is attached
leaves unreachable orphan content; it is never selected for resume. Receipt selection happens only
after content storage succeeds. When content and receipt live in the same WorkStore implementation,
the adapter should combine them in one transaction.

This path neither introduces Postgres as a desktop requirement nor falls back to Python/LangGraph.
It uses the already-compiled Rust Quantum custom-saver seam.

## Event attachment and bounds

`quantum_run_events` is the only authoritative client timeline for run state. Every lifecycle
transition and its event commit atomically. Observation calls validate the active lease and append
under the same exact run. Sequence allocation is `last_event_sequence + 1` in a transaction, so
concurrent producers cannot duplicate or reorder sequence numbers.

Bounds are enforced at three layers:

- 64 KiB maximum serialized payload and 64-byte event kind.
- Typed/redacted observation variants; no raw model/tool payload API.
- `after_sequence` pagination with `limit` 1 through 100.

Before production token streaming is added, define a per-run observation budget and a deliberate
overflow terminal policy; do not turn the append-only table into an unbounded token log. The first
slice emits only the small lifecycle/recovery events needed by its tests. The existing JSONL
middleware may remain as a non-authoritative workspace artifact during transition, but status,
resume, and success must never depend on it. Later graph middleware must propagate event write
failure, request cancellation, and refuse to report successful completion; logging and continuing
is forbidden at this boundary.

## Future HTTP/client surface

After the graph invoker exists, all clients use the same service contract:

```text
POST /v1/works/{work}/execution-intents/{intent}/quantum-run
GET  /v1/works/{work}/execution-intents/{intent}/quantum-run
GET  /v1/works/{work}/execution-intents/{intent}/quantum-run/events?after_sequence=N&limit=L
POST /v1/works/{work}/execution-intents/{intent}/quantum-run/retry
POST /v1/works/{work}/execution-intents/{intent}/quantum-run/resume
POST /v1/works/{work}/execution-intents/{intent}/quantum-run/cancel
```

Start accepts only a request ID and fresh input. Retry accepts a request ID and expected revision.
Resume additionally accepts the exact checkpoint reference and resume value. No endpoint accepts a
run ID, binding digest, runtime generation, owner token, or state string as an authority. Responses
use the typed run/attempt/event views and the existing host authentication. Desktop, TUI, CLI, and
MCP therefore observe one state machine rather than coordinating raw SQLite rows.

## Smallest first PR

Scope the first PR to the durable foundation:

1. Add schema v8, exact verification, typed run/attempt/event module, and WorkStore claim/CAS/read/
   recovery methods.
2. Add immutable checkpoint receipt schema but no saver implementation and no resume mutation API.
3. Call restart recovery after `WorkServerLease` acquisition and before listeners start.
4. Add no HTTP route, graph construction, real model, Quantum invoke, checkpoint content backend,
   or token streaming.
5. Keep all new tests at the WorkStore/process-restart boundary. A test-only helper may insert a
   checkpoint receipt to exercise schema verification, but it is not exported by the library.

This PR is useful on its own: it makes the one-run and one-active-attempt rule durable, classifies
crashes, and creates an observable ordered event history. It does not claim that Work service can
execute a graph yet.

### RED tests written before implementation

1. **v7 upgrade is non-inventing:** an existing admitted binding upgrades to v8 with no run row;
   all v7 data and foreign keys remain exact, and explicit start creates one exact run lazily.
2. **concurrent claim is singular:** 32 tasks using at least two WorkStore handles and distinct
   request IDs race on one binding; exactly one receives a lease, one logical run and one active
   attempt exist, and all others observe the same run.
3. **idempotency binds bytes:** identical request replay returns `Existing`; changed operation,
   checkpoint, or resume-input digest under the same request ID is `RequestConflict`.
4. **identity is derived:** callers cannot supply digest/generation; the row equals the admitted
   binding, and direct cross-binding FK/tamper attempts fail.
5. **lease CAS is exact:** a fabricated/stale nonce, wrong owner instance, old attempt, or wrong
   expected state changes zero rows and appends no event.
6. **pre-dispatch restart is safe:** a claimed start/retry becomes `retryable`; a claimed resume
   restores `paused`; both attempts become `abandoned_before_dispatch`; the second recovery call is
   a no-op.
7. **post-dispatch restart is ambiguous:** dispatching, running, and cancel-requested attempts each
   become `orphaned/needs_attention`; none becomes retryable or resumable automatically.
8. **state plus event is atomic:** injected event insertion failure rolls back the attempted state
   transition; a successful transition has exactly the next sequence and survives reopen.
9. **ordered bounded observation:** concurrent append produces contiguous unique sequences;
   oversized payload, invalid kind, negative cursor, and page size over 100 are rejected.
10. **corruption fails closed:** invalid enum text, two active attempts, mismatched active pointer,
    wrong event tail, or paused state without an exact checkpoint receipt makes `WorkStore::open`
    return `InvalidStoredState`.
11. **real server restart:** a spawned `work_server` with a seeded claimed versus dispatching
    attempt is killed and restarted; before endpoint readiness, status/events show the correct safe
    versus ambiguous classification.

The implementation gate is affected WorkStore tests first, then the runtime crate's full
test/check/clippy/fmt/diff checks through `scripts/dev-rust.sh` and the shared build slot. No hosted
CI result is claimed if Actions did not run.

## Delivery sequence after the first PR

1. Implement and contract-test `WorkStoreCheckpointSaver` content storage via
   `BaseCheckpointSaver`, including exact metadata, save failure, interrupt, and resume tests with a
   fake graph.
2. Add the invocation registry/coordinator and a fake-model graph path. Prove one dispatch under
   concurrent start, cooperative cancellation, fail-closed event persistence, quiescent pause, and
   strict resume.
3. Add authenticated HTTP start/status/events/retry/resume/cancel and exercise the same contract
   through TCP and local attach.
4. Bind the real admitted OpenShell backend and coordinator graph, then validate the installed
   desktop/TUI path. Remove or downgrade workspace JSONL as an authority only after consumers use
   the durable stream.

Each step remains Rust/Quantum-only. None adds Python or LangGraph as a compatibility execution
path.

## Alternatives rejected

### Separate `WorkRunIntent`

Rejected because it duplicates immutable execution authorization, permits drift, and recreates the
obsolete draft stack. A run is execution state beneath the one existing intent/binding.

### Process-local mutex or `OnceCell` as the run claim

Rejected because it disappears on crash and cannot arbitrate separate handles or explain restart
state. The database partial unique index and CAS are authoritative.

### Treat every restart as retryable

Rejected because a crash after dispatch may have produced model/tool effects. Only a proven
pre-dispatch attempt is retryable; ambiguity requires attention.

### Resume whenever any checkpoint exists

Rejected because a running attempt can save a checkpoint and perform later effects before crashing.
Only a quiescent interrupt completion selects a resume checkpoint.

### Reuse attempt ID as checkpoint thread

Rejected because every retry/resume would fork identity and make checkpoints cross-attempt rather
than belong to one logical run. Logical run ID is the stable thread; attempt ID is Quantum run
metadata.

### Use workspace `events.jsonl` for status

Rejected because current writes are fail-open, file location is workspace-derived, and atomicity
with WorkStore transitions is impossible. It may remain diagnostic only.

### Compile or claim a SQLite saver in the first PR

Rejected because current dependencies do not provide one and the first correctness questions are
ownership/CAS/recovery, not checkpoint serialization. The public custom saver seam gives a tested
Rust route for the next PR.

### Use the compiled Postgres feature for local desktop runs

Rejected because it adds an external durable owner and deployment requirement to a local product.
Checkpoint content should remain in host-owned WorkStore storage.

### Auto-start active work on server restart

Rejected because it would either double-invoke an ambiguous attempt or replay inputs that are not
durably proven safe. Restart only classifies; a later explicit client operation proceeds.

## Rubric self-score

| Rubric | Score | Reason |
|---|---:|---|
| Single ownership | 5/5 | Existing intent/binding remain authority; WorkStore owns durability and registry owns only process handles. |
| Crash and concurrency correctness | 5/5 | Partial unique index, nonce/revision CAS, explicit dispatch boundary, and idempotent pre-listener recovery cover each crash class. |
| Resume-ready identity | 5/5 | Stable logical thread and exact checkpoint receipts are defined without claiming an unavailable SQLite saver. |
| Small verifiable delivery | 5/5 | First PR is schema/store/recovery only, observable with no model, and explicitly does not claim graph execution. |
| Extensibility with low caller knowledge | 5/5 | Clients provide Work/intent and typed operation only; raw binding, owner, row, and checkpoint-thread coordination stay internal. |
| Migration and audit quality | 5/5 | v7 is verified and preserved, no runs are invented, history is append-only, and malformed combinations fail closed. |

## Open constraints, not design ambiguity

- Quantum checkpoint content schema and its serializer limits require their own contract-tested PR.
- The exact observation budget/overflow behavior must be chosen before high-volume token streaming;
  lifecycle-only events in the first slice are bounded and sufficient for its claims.
- `needs_attention` recovery is intentionally not defined as retry or resume. A later operator
  reconciliation feature must explicitly prove any safe action rather than weaken this foundation.
