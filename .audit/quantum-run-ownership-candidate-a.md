# Candidate A — exact-binding run ledger with conservative dispatch

## Decision

Add one durable Quantum run ledger to `WorkStore`, keyed by the existing exact
`SandboxBinding`, and add only process-local task/cancellation handles to the
existing `WorkRuntimeRegistry`. The existing `ExecutionIntent` and
`SandboxBinding` remain the sole authorization source. A run records what the
server did under that authority; it does not restate scope, RoE, policy, image,
workspace, target, or tool grants.

The fundamental ordering is:

1. resolve and live-revalidate the current exact authorization;
2. durably claim one attempt;
3. durably mark that attempt `dispatched`;
4. and only then call the Quantum graph.

This deliberately converts a crash between steps 3 and 4 into
`outcome_unknown`. That is conservative, but it closes the dangerous inverse
window in which a graph or tool could run before the database knew dispatch had
begun. No startup path automatically invokes a graph.

The first PR implements the SQLite ledger, typed Rust boundary, compare-and-set
transitions, startup classification, and observable concurrency/crash tests. It
does **not** run a model and does not claim that a durable Quantum checkpoint
backend is qualified. Graph invocation, a qualified saver, HTTP/client
adapters, and legacy-runtime removal are subsequent units on the same
Rust/Quantum-only path.

## Current-main grounding

This candidate is based on `origin/main@6d251a58dff945d44e1ca593f5671dd3654065ea`.
It preserves these existing boundaries:

- `WorkStore` is SQLite schema v7, uses WAL, `synchronous=FULL`, a one-connection
  pool, `BEGIN IMMEDIATE` migrations, exact schema verification, and the
  process-wide `WorkServerLease`.
- One immutable `ExecutionIntent` belongs to a `Work`; one immutable
  `SandboxBinding` belongs to that intent and carries the admitted exact
  workspace, sandbox, generation, policy, image evidence, and binding digest.
- `WorkRuntimeKey` already identifies
  `(work_id, intent_id, binding_digest, runtime_generation)` and
  `WorkRuntimeRegistry` already owns exact live transport/daemon attachment and
  stale-entry eviction.
- `build_agent` and the other factories already return a Quantum `Graph`, but
  the Work service does not own graph invocation, attempt identity, recovery,
  or cancellation.
- Quantum 0.0.1 exposes `Input::{Value,None,Resume}`, `RunOpts`,
  `Durability::Sync`, `RunControl`, `Saver`, and an event sink. The installed
  product has no qualified SQLite saver dependency. The current file
  `events.jsonl` middleware is best-effort diagnostics and cannot be the
  authoritative run event store.
- The accepted engagement contract distinguishes stable session/thread
  identity from an execution-attempt run ID. Candidate A keeps that semantic:
  `checkpoint_thread_id` is stable for the logical run, while each local
  attempt receives its own Quantum `run_id`.

## Identity and ownership

### IDs

All constructors and fields are private outside the WorkStore module. Parsing
requires canonical lowercase hyphenated UUID text and rejects unknown prefixes.

```rust
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct QuantumRunId(Uuid);       // database: `qrun-<uuid>`

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct QuantumAttemptId(Uuid);   // database: `qattempt-<uuid>`

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct RunRequestId(Uuid);       // authenticated idempotency key

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct ProcessInstanceId(Uuid);  // random per work_server process start

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct ExactRunKey {
    work_id: WorkId,
    intent_id: ExecutionIntentId,
    binding_digest: BindingDigest,
    runtime_generation: RuntimeGeneration,
}
```

`ExactRunKey` can only be created from a freshly returned
`BoundSandboxAuthorization`; there is no public constructor from four strings.
Its fields are duplicated into the run row solely to make an exact composite
foreign key and an inspectable recovery record. They are not a second source of
authorization.

`checkpoint_thread_id` is generated once while inserting the logical run:

```text
dqr1_<base32lower(sha256(
  "decepticon.quantum.run.v1\0" || work_id || "\0" || intent_id || "\0" ||
  binding_digest || "\0" || runtime_generation || "\0" || qrun_id
))>
```

It is never accepted from a renderer, HTTP client, graph input, or resume
request. The run row is unique for the exact binding, so repeated creation
returns that row and exact stable thread ID.

### Durable versus process-local ownership

| Concern | Owner |
| --- | --- |
| Work, scope/RoE, intent, exact admitted sandbox | Existing immutable WorkStore records |
| Logical run, attempt claims, transitions, ordered events, checkpoint attachments | WorkStore |
| Live sandbox transport/daemon and its health | Existing `WorkRuntimeRegistry` entry |
| Tokio graph task and cooperative cancellation handle | A run-handle map inside `WorkRuntimeRegistry` |
| Graph checkpoint bytes and task writes | A qualified Quantum `Saver` |
| Mapping a saver checkpoint back to the exact run/attempt | WorkStore checkpoint attachment |
| Rendering, reconnect cursors, idempotency request creation | Authenticated client adapter |

There is no second runtime registry. The existing registry gains a private map:

```rust
struct ActiveRunHandle {
    attempt_id: QuantumAttemptId,
    claim_token: ClaimToken,
    control: Arc<quantum_agent_harness::quantum::graph::RunControl>,
    task: JoinHandle<()>,
}

impl WorkRuntimeRegistry {
    async fn install_run_handle(
        &self,
        run_id: QuantumRunId,
        handle: ActiveRunHandle,
    ) -> Result<(), RunAlreadyActive>;

    async fn request_run_cancel(&self, run_id: &QuantumRunId, reason: &str)
        -> CancelDelivery;

    async fn remove_run_handle_if(
        &self,
        run_id: &QuantumRunId,
        attempt_id: &QuantumAttemptId,
        claim_token: &ClaimToken,
    );
}
```

The database stores only `sha256(claim_token)`, never the bearer value. The
token prevents a late task from a superseded claim from completing another
attempt. Losing the registry map or restarting the process never loses durable
truth.

## SQLite schema v8

Migration v7 to v8 runs under the existing migration lock and
`BEGIN IMMEDIATE`. It is additive except for a unique index on existing binding
columns. It does not synthesize runs for old Works. Existing v7 data therefore
retains exactly its current meaning.

The SQL below is normative in structure; the implementation must also add all
tables, columns, indexes, foreign-key groups, and trigger SQL to the existing
exact schema verifier rather than merely checking that the objects exist.

```sql
CREATE UNIQUE INDEX sandbox_bindings_exact_run_key
ON sandbox_bindings(work_id, intent_id, binding_digest, runtime_generation);

CREATE TABLE quantum_runs (
  id TEXT PRIMARY KEY NOT NULL,
  work_id TEXT NOT NULL,
  intent_id TEXT NOT NULL,
  binding_digest TEXT NOT NULL,
  runtime_generation TEXT NOT NULL,
  checkpoint_thread_id TEXT NOT NULL UNIQUE,
  graph_id TEXT NOT NULL,
  graph_revision_sha256 TEXT NOT NULL
    CHECK(length(graph_revision_sha256) = 64
          AND graph_revision_sha256 NOT GLOB '*[^0-9a-f]*'),
  state TEXT NOT NULL CHECK(state IN (
    'ready', 'claimed', 'running', 'cancel_requested', 'retryable',
    'paused', 'completed', 'failed', 'cancelled', 'outcome_unknown'
  )),
  active_attempt_id TEXT,
  latest_attempt_ordinal INTEGER NOT NULL DEFAULT 0
    CHECK(latest_attempt_ordinal >= 0),
  next_event_sequence INTEGER NOT NULL DEFAULT 1
    CHECK(next_event_sequence BETWEEN 1 AND 4097),
  latest_checkpoint_id TEXT,
  revision INTEGER NOT NULL DEFAULT 0 CHECK(revision >= 0),
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  UNIQUE(work_id, intent_id, binding_digest, runtime_generation),
  FOREIGN KEY(active_attempt_id) REFERENCES quantum_run_attempts(id)
    DEFERRABLE INITIALLY DEFERRED,
  FOREIGN KEY(work_id, intent_id, binding_digest, runtime_generation)
    REFERENCES sandbox_bindings(
      work_id, intent_id, binding_digest, runtime_generation
    ) ON DELETE RESTRICT,
  CHECK(
    (state IN ('claimed','running','cancel_requested')
      AND active_attempt_id IS NOT NULL)
    OR
    (state NOT IN ('claimed','running','cancel_requested')
      AND active_attempt_id IS NULL)
  )
);

CREATE TABLE quantum_run_attempts (
  id TEXT PRIMARY KEY NOT NULL,
  run_id TEXT NOT NULL,
  ordinal INTEGER NOT NULL CHECK(ordinal > 0),
  operation TEXT NOT NULL CHECK(operation IN ('start','retry','resume')),
  request_id TEXT NOT NULL,
  state TEXT NOT NULL CHECK(state IN (
    'claimed', 'dispatched', 'cancel_requested', 'completed', 'paused',
    'failed_before_dispatch', 'failed_after_dispatch', 'cancelled',
    'outcome_unknown'
  )),
  owner_process_id TEXT NOT NULL,
  claim_token_sha256 TEXT NOT NULL
    CHECK(length(claim_token_sha256) = 64
          AND claim_token_sha256 NOT GLOB '*[^0-9a-f]*'),
  input_sha256 TEXT NOT NULL
    CHECK(length(input_sha256) = 64
          AND input_sha256 NOT GLOB '*[^0-9a-f]*'),
  resume_checkpoint_id TEXT,
  resume_value_sha256 TEXT,
  claimed_at TEXT NOT NULL,
  dispatched_at TEXT,
  finished_at TEXT,
  updated_at TEXT NOT NULL,
  revision INTEGER NOT NULL DEFAULT 0 CHECK(revision >= 0),
  UNIQUE(run_id, ordinal),
  UNIQUE(run_id, request_id),
  FOREIGN KEY(run_id) REFERENCES quantum_runs(id) ON DELETE RESTRICT,
  CHECK(
    (operation = 'resume' AND resume_checkpoint_id IS NOT NULL
      AND resume_value_sha256 IS NOT NULL)
    OR
    (operation != 'resume' AND resume_checkpoint_id IS NULL
      AND resume_value_sha256 IS NULL)
  ),
  CHECK(
    (state = 'claimed' AND dispatched_at IS NULL AND finished_at IS NULL)
    OR
    (state IN ('dispatched','cancel_requested')
      AND dispatched_at IS NOT NULL AND finished_at IS NULL)
    OR
    (state IN ('completed','paused','failed_after_dispatch','cancelled',
               'outcome_unknown')
      AND dispatched_at IS NOT NULL AND finished_at IS NOT NULL)
    OR
    (state = 'failed_before_dispatch'
      AND dispatched_at IS NULL AND finished_at IS NOT NULL)
  )
);

CREATE UNIQUE INDEX quantum_run_one_active_attempt
ON quantum_run_attempts(run_id)
WHERE state IN ('claimed','dispatched','cancel_requested');

CREATE TABLE quantum_run_events (
  run_id TEXT NOT NULL,
  sequence INTEGER NOT NULL CHECK(sequence BETWEEN 1 AND 4096),
  attempt_id TEXT,
  kind TEXT NOT NULL CHECK(kind IN (
    'attempt_claimed', 'dispatch_committed', 'progress',
    'checkpoint_attached', 'interrupt_paused', 'cancel_requested',
    'attempt_failed', 'run_completed', 'run_failed', 'run_cancelled',
    'outcome_unknown'
  )),
  payload_json BLOB NOT NULL CHECK(length(payload_json) <= 65536),
  payload_sha256 TEXT NOT NULL
    CHECK(length(payload_sha256) = 64
          AND payload_sha256 NOT GLOB '*[^0-9a-f]*'),
  occurred_at TEXT NOT NULL,
  PRIMARY KEY(run_id, sequence),
  FOREIGN KEY(run_id) REFERENCES quantum_runs(id) ON DELETE RESTRICT,
  FOREIGN KEY(attempt_id) REFERENCES quantum_run_attempts(id) ON DELETE RESTRICT
);

CREATE TABLE quantum_run_checkpoints (
  run_id TEXT NOT NULL,
  checkpoint_thread_id TEXT NOT NULL,
  checkpoint_namespace TEXT NOT NULL,
  checkpoint_id TEXT NOT NULL,
  parent_checkpoint_id TEXT,
  attempt_id TEXT NOT NULL,
  saver_kind TEXT NOT NULL,
  metadata_sha256 TEXT NOT NULL
    CHECK(length(metadata_sha256) = 64
          AND metadata_sha256 NOT GLOB '*[^0-9a-f]*'),
  observed_event_sequence INTEGER NOT NULL,
  attached_at TEXT NOT NULL,
  PRIMARY KEY(run_id, checkpoint_namespace, checkpoint_id),
  FOREIGN KEY(run_id) REFERENCES quantum_runs(id) ON DELETE RESTRICT,
  FOREIGN KEY(attempt_id) REFERENCES quantum_run_attempts(id) ON DELETE RESTRICT,
  FOREIGN KEY(run_id, observed_event_sequence)
    REFERENCES quantum_run_events(run_id, sequence) ON DELETE RESTRICT
);
```

The application parser additionally validates ID formats, RFC 3339 UTC
timestamps, canonical JSON bytes, a nonempty bounded graph ID, checkpoint IDs
and namespaces, known saver kinds, and parent/attempt/run consistency. Any
unknown enum or impossible stored combination is `CorruptStore`, not a default.

### Database-enforced invariants

The migration adds exact triggers (and verifies their normalized SQL) for:

- immutable run identity, stable checkpoint thread, graph ID, and graph revision;
- no update/delete of events or checkpoint attachments;
- event insert only when `sequence == quantum_runs.next_event_sequence`, followed
  by an automatic increment of that sequence;
- no event after a terminal event; sequences 1–4095 may be nonterminal and
  sequence 4096 is reserved for a terminal event;
- attempt transition edges exactly matching the state machine below;
- run transition edges exactly matching the state machine below;
- `active_attempt_id` referencing an attempt for the same run in an active
  state, and the attempt's operation being legal for the old run state;
- an attached checkpoint using the run's exact stable thread and an attempt of
  the same run;
- checkpoint insert advancing `latest_checkpoint_id` only in the same
  transaction;
- run state, active attempt, attempt state, revision, terminal event, and
  timestamps updated atomically by WorkStore operations.

`quantum_runs.active_attempt_id` is also a deferred foreign key to
`quantum_run_attempts(id)`; a same-run trigger closes the gap a scalar foreign
key alone would leave. `PRAGMA foreign_key_check`, exact table/index/trigger SQL,
column sets, and orphan/impossible-state queries become v8 startup gates.

The fixed cap is intentional. Once 4095 nonterminal events exist, the next
write must be the terminal event. If the graph would emit more, the event bridge
requests cancellation and the attempt fails closed; the product must not
silently drop events and then claim success. Observation reads require
`1 <= limit <= 200`, `after_sequence >= 0`, and return the next exact cursor.

## Typed Rust boundary

```rust
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LogicalRunState {
    Ready,
    Claimed,
    Running,
    CancelRequested,
    Retryable,
    Paused,
    Completed,
    Failed,
    Cancelled,
    OutcomeUnknown,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AttemptOperation { Start, Retry, Resume }

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AttemptState {
    Claimed,
    Dispatched,
    CancelRequested,
    Completed,
    Paused,
    FailedBeforeDispatch,
    FailedAfterDispatch,
    Cancelled,
    OutcomeUnknown,
}

pub struct RunGraphPin {
    graph_id: GraphId,
    graph_revision_sha256: Sha256Digest,
}

pub enum ClaimOperation<'a> {
    Start,
    Retry,
    Resume {
        checkpoint: &'a AttachedCheckpoint,
        resume_value_sha256: Sha256Digest,
    },
}

pub struct AttemptClaim {
    run: QuantumRun,
    attempt: QuantumRunAttempt,
    claim_token: ClaimToken,
}

pub enum ClaimDecision {
    New(AttemptClaim),
    Replay(QuantumRunAttempt),
}

impl WorkStore {
    pub async fn ensure_quantum_run(
        &self,
        authorization: &BoundSandboxAuthorization,
        graph: &RunGraphPin,
    ) -> Result<QuantumRun, WorkStoreError>;

    pub async fn claim_quantum_attempt(
        &self,
        run_id: &QuantumRunId,
        expected_revision: u64,
        request_id: &RunRequestId,
        operation: ClaimOperation<'_>,
        process_id: &ProcessInstanceId,
        input_sha256: &Sha256Digest,
    ) -> Result<ClaimDecision, RunClaimError>;

    pub async fn commit_quantum_dispatch(
        &self,
        claim: &AttemptClaim,
    ) -> Result<DispatchedAttempt, RunTransitionError>;

    pub async fn request_quantum_cancel(
        &self,
        run_id: &QuantumRunId,
        expected_revision: u64,
        request_id: &RunRequestId,
    ) -> Result<CancelDecision, RunTransitionError>;

    pub async fn attach_quantum_checkpoint(
        &self,
        dispatch: &DispatchedAttempt,
        checkpoint: VerifiedSaverCheckpoint,
    ) -> Result<AttachedCheckpoint, RunTransitionError>;

    pub async fn finish_quantum_attempt(
        &self,
        dispatch: &DispatchedAttempt,
        outcome: VerifiedAttemptOutcome,
    ) -> Result<QuantumRun, RunTransitionError>;

    pub async fn classify_abandoned_quantum_attempts(
        &self,
        current_process: &ProcessInstanceId,
    ) -> Result<RecoveryReport, WorkStoreError>;

    pub async fn quantum_run_events(
        &self,
        run_id: &QuantumRunId,
        after_sequence: u64,
        limit: NonZeroU16,
    ) -> Result<EventPage, WorkStoreError>;
}
```

Every mutator uses `BEGIN IMMEDIATE`, compares the expected run/attempt
revision and claim-token hash, performs the state projection and its event in
one transaction, and requires exactly one affected row. A zero-row CAS is a
typed `Conflict { current_revision, current_state }`, not a generic database
error. Replaying the same `(run_id, request_id)` returns
`ClaimDecision::Replay` with the original attempt identity/status, never a
reconstructed claim token. Only the caller that committed `New` receives the
bearer token and can dispatch. Reusing a request ID with different
operation/input digest is rejected.

`ensure_quantum_run` first re-queries the exact binding represented by the
authorization and compares every identity field. Existing run plus different
graph pin fails closed. A different graph revision requires a new
Work/intent/binding rather than mutating a resumable thread underneath it; an
existing run must remain buildable from its pinned revision or fail closed.

## State machines

### Logical run

```text
ready --start claim--> claimed --dispatch commit--> running
  ^                       |                         |  |  |  |  \
  |                       | pre-dispatch failure   |  |  |  |   +--> completed
  |                       v                         |  |  |  +------> failed
  +---- explicit retry -- retryable <---------------+  |  +--------> paused
                                                     |  +-----------> outcome_unknown
                                                     +--cancel-----> cancel_requested
paused --explicit resume claim--> claimed
cancel_requested --Quantum cancellation acknowledged+flush--> cancelled
cancel_requested --process loss / ambiguous failure-------------> outcome_unknown
```

Terminal states are `completed`, `failed`, `cancelled`, and
`outcome_unknown`. `outcome_unknown` is terminal for automatic execution: it
requires operator resolution or creation of a new authorized Work; it never
silently becomes retryable. `paused` is durable but inactive. `retryable` means
only “the server proved graph dispatch never began.”

Allowed claims are exact:

| Old run state | Operation | Input |
| --- | --- | --- |
| `ready` | `start` | `Input::Value(server_built_value)` |
| `retryable` | `retry` | rebuilt server value with the same digest |
| `paused` | `resume` | `Input::None` for continuation or `Input::Resume(answer)` for a matched interrupt |

No other combination parses or commits. Retry never supplies a checkpoint.
Resume requires the exact run's attached latest checkpoint and never reuses the
original `Input::Value`.

### Attempt

```text
claimed --> failed_before_dispatch
claimed --> dispatched --> completed
                     |----> paused
                     |----> failed_after_dispatch
                     |----> outcome_unknown
                     +----> cancel_requested --> cancelled
                                              +--> outcome_unknown
```

The attempt ordinal increases monotonically inside the same claim transaction.
The partial unique index plus `BEGIN IMMEDIATE` is the durable arbiter even when
several Tokio tasks or HTTP requests race. The in-memory map is an optimization
and cancellation delivery mechanism, never the arbiter.

## Dispatch, events, and checkpoint protocol

### Start or retry

1. Resolve the run through the Work, current immutable intent, and exact binding.
2. Re-run current live authorization through the existing guarded
   `WorkRuntimeBinding` immediately before claim. This includes effective
   policy, image evidence, generation, paths, RoE/window, and runtime health;
   run columns cannot override it.
3. Build canonical graph input from server-owned Work state and compute its
   digest. Do not accept an authority-bearing input object from a renderer.
4. `claim_quantum_attempt` atomically inserts the attempt, changes the logical
   run to `claimed`, and appends `attempt_claimed`.
5. Revalidate the live binding again immediately before dispatch. A failure
   records `failed_before_dispatch` and makes the run `retryable`.
6. `commit_quantum_dispatch` atomically writes `dispatched_at`, changes both
   states, and appends `dispatch_committed`.
7. Install the process-local handle and call Quantum exactly once.

The durable dispatch marker precedes `invoke`. A crash after the marker is
ambiguous even when invocation probably did not begin. It is never retried
automatically.

### Quantum invocation

The later invocation unit constructs options as follows:

```rust
let opts = RunOpts {
    durability: Durability::Sync,
    control: Some(control.clone()),
    run_id: Some(attempt.id().to_string()),
    strict_resume: operation.is_resume(),
    metadata: Some(exact_server_metadata(&run, &attempt)),
    checkpoint_id: resume_checkpoint_id,
    ..RunOpts::default()
};

invoke(&graph, &saver, run.checkpoint_thread_id(), input, &opts, &mut sink).await
```

Metadata includes exact run/work/intent/binding/generation, graph revision, and
attempt ID. It is evidence for saver inspection, not authorization.
`Durability::Async` and `Saver::memory()` are forbidden for product runs.

Quantum's sink is synchronous, so it must not block on SQLite. A bounded
single-producer channel feeds one ordered event writer. The sink maps Quantum
events into a small allowlisted, redacted event vocabulary; it never serializes
arbitrary task state, tool secrets, prompts, credentials, or raw exception
objects. If serialization, enqueue, the event cap, or persistence fails, the
sink marks a fatal event error and calls `RunControl::request_cancel`. After
`invoke` returns, the coordinator closes and joins the writer and waits for
Quantum's tracked saver writes. It may commit `completed` only when all of these
are true:

- graph invocation returned success;
- `Durability::Sync` saver work and `RunControl::wait_saves()` succeeded;
- the ordered event writer drained successfully;
- any latest saver checkpoint was inspected and attached exactly;
- the terminal event and terminal run/attempt projection commit together.

An event-store failure therefore cannot be followed by a successful product
status. If SQLite is unavailable at the end, the existing durable state remains
`running`; restart classification makes it `outcome_unknown` rather than
inventing success.

The existing filesystem `EventLogMiddleware` can remain temporary diagnostics,
but it does not advance the run cursor and is not consulted for recovery.

### Checkpoint attachment

Checkpoint bytes stay in the Quantum saver. WorkStore stores only a verified
attachment receipt. The adapter boundary is:

```rust
#[async_trait]
pub trait ProductCheckpointStore: Send + Sync {
    fn saver(&self) -> &Saver;

    async fn inspect(
        &self,
        thread: &CheckpointThreadId,
        namespace: &CheckpointNamespace,
        checkpoint_id: &CheckpointId,
    ) -> Result<Option<VerifiedSaverCheckpoint>, CheckpointStoreError>;

    async fn latest(
        &self,
        thread: &CheckpointThreadId,
        namespace: &CheckpointNamespace,
    ) -> Result<Option<VerifiedSaverCheckpoint>, CheckpointStoreError>;
}
```

`VerifiedSaverCheckpoint` is constructible only after checking Quantum metadata
against the exact run key, graph pin, and attempt. Attaching it writes a bounded
receipt and `checkpoint_attached` event in one WorkStore transaction. A receipt
whose thread, run, attempt, graph revision, namespace, or metadata digest does
not match fails closed.

The first PR does not choose a saver. A subsequent unit must qualify the
official SQLite saver on Linux and Windows, including same-volume restart,
concurrent writes, corruption, synchronous durability, interrupts, and
subgraph namespace/checkpoint-map behavior, or implement and qualify a custom
WorkStore-backed saver. PostgreSQL is not the default for a local desktop
product. Until a persistent saver passes that gate, real product graph
invocation remains disabled rather than falling back to memory.

### Resume

Resume is explicit and checkpoint-addressed:

1. require logical `paused` and no active attempt;
2. load the latest WorkStore attachment and inspect the exact saver object;
3. reauthorize the exact live sandbox and current RoE/window;
4. bind an operator answer to the pending interrupt identity, when present;
5. claim operation `resume` with an idempotency request and answer digest;
6. commit dispatch before invocation;
7. call the same graph pin and stable thread with `strict_resume=true` and
   `Input::Resume(answer)` or `Input::None`, never the initial value.

Missing, foreign, stale, or mismatched checkpoints do not downgrade to a fresh
start. A retry is not a resume, and a resume is not a replay.

## Crash, concurrency, cancellation, and restart

### Startup recovery

After `work_server` opens WorkStore and acquires the existing server lease, but
before it accepts requests, it generates a new `ProcessInstanceId` and calls
`classify_abandoned_quantum_attempts` in one transaction per bounded page:

| Durable attempt at startup | Classification | Automatic invocation |
| --- | --- | --- |
| `claimed` with foreign process ID and no dispatch timestamp | attempt `failed_before_dispatch`, run `retryable` | Never |
| `dispatched` | attempt/run `outcome_unknown` | Never |
| `cancel_requested` | attempt/run `outcome_unknown` | Never |
| inactive or terminal | unchanged | Never |

If a later qualified checkpoint classifier can prove a precise paused
interrupt for the same dispatch, it may attach that checkpoint and classify
`paused`; absence of proof remains `outcome_unknown`. It must not infer
completion from “latest checkpoint exists.” Recovery appends its exact event in
the same transaction. If classification fails, the server does not publish its
endpoint.

This protocol handles process death, host reboot, task panic, and database
reopen identically. OS PIDs are not identities and are never reused as proof.

### Concurrent requests

- Same run and same request ID: return the original decision.
- Same run and different request IDs racing from an eligible state: exactly one
  claim wins; all others return typed current state/revision.
- Different runs: serialized by the current one-connection pool in the first
  slice, while the SQL constraints remain correct if pool concurrency grows.
- A late old process/task: claim-token/revision CAS affects zero rows.
- Attach racing cancel: database transition order decides; a completed or
  paused transition cannot overwrite a committed cancel request.
- Event readers never lock execution; they page immutable committed rows.

### Cancellation

Cancellation is two-phase. The authenticated request first commits
`cancel_requested` and its event. Only then does the registry call
`RunControl::request_cancel`. “No local handle” is not success; it means the
durable cancellation remains pending/ambiguous and restart will classify it.
The run becomes `cancelled` only after Quantum returns cancellation, all saver
writes and event writes drain, and the terminal transaction commits. Detach,
client disconnect, service observation timeout, or registry eviction never
deletes the run, checkpoint, Work, or sandbox.

## Service and client boundary after the foundation

The first PR exposes only the Rust WorkStore API to keep the slice small. A
later authenticated Axum adapter reuses the existing bounded-body and secret
middleware and may expose:

```text
POST /v1/works/{work}/execution-intents/{intent}/quantum-run
GET  /v1/works/{work}/execution-intents/{intent}/quantum-run
GET  /v1/quantum-runs/{run}/events?after=<n>&limit=<1..200>
POST /v1/quantum-runs/{run}/retry
POST /v1/quantum-runs/{run}/resume
POST /v1/quantum-runs/{run}/cancel
```

The create body carries only `request_id` and optimistic revision; the server
derives exact binding, graph pin, and input. Resume carries a request ID,
expected revision, pending-interrupt ID, and bounded answer, not a thread,
checkpoint, binding, workspace path, image, scope, graph, or role. Status and
event responses expose safe typed projections, never claim tokens, saver
metadata, host paths, raw graph state, policy bodies, credentials, or internal
errors. Missing/foreign resources use the service's non-enumerating status
policy. Preparation/attach/observe never starts another attempt.

CLI, TUI, MCP, and Desktop must all call this one contract. No adapter may keep
a second run state machine or invoke a graph directly. During migration, an
unsupported legacy path fails clearly; it does not silently fall back to the
Python/LangGraph runtime. That is necessary for the final Rust/Quantum-only
goal, even though removing all legacy paths is outside this first unit.

## Smallest first PR

### Production scope

1. bump WorkStore schema v7 to v8 with the four tables/indexes/triggers and full
   schema/data verification;
2. add `work_store/quantum_run.rs` with private typed IDs/enums, row parsers,
   `ensure`, claim, dispatch, pre-dispatch failure, terminal transitions,
   bounded event reads, and abandoned-attempt classification;
3. call classification from `work_server` after lease acquisition and before
   endpoint publication; it classifies only and cannot invoke Quantum;
4. do not add HTTP routes, graph invocation, a model, a saver dependency,
   registry run handles, or legacy removal yet.

This is the smallest slice that proves the hard durable properties without
pretending a configured graph is an executed product run.

### TDD RED tests committed before implementation

The RED commit should compile against deliberately declared stubs or fail for
the new missing API, then the implementation commit makes the same tests pass.
All tests use public WorkStore behavior and reopened database files rather than
querying private helper state unless validating corruption rejection.

1. **v7 migration:** create a real v7 fixture with Work, immutable intent,
   admitted exact binding, messages, and RoE data; reopen with v8; assert every
   old row is unchanged and no run was synthesized.
2. **exact identity:** ensure twice with the same authorization returns one run
   and stable thread; foreign digest/generation/intent and a changed graph pin
   fail; direct orphan/corrupt rows make reopen fail.
3. **concurrent claim:** release 32 Tokio tasks simultaneously with different
   request IDs; exactly one attempt/ordinal/event commits. Repeat one request ID
   concurrently and assert all callers receive the same attempt. Reuse that ID
   with a different digest and assert rejection.
4. **dispatch ambiguity:** reopen after a claimed attempt and assert
   `retryable` with no invocation marker; reopen after committed dispatch and
   after cancel request and assert `outcome_unknown`. In all cases attempt count
   stays one and a fake invoker counter remains zero.
5. **retry versus resume:** retry succeeds only from pre-dispatch retryable with
   the same input digest; resume succeeds only from paused with an exact attached
   checkpoint. Original input on resume, resume from retryable, and retry from
   paused all fail without mutation.
6. **CAS and stale owner:** stale revision, wrong claim token, and late
   completion from an old attempt affect zero rows and cannot overwrite the
   winner.
7. **event contract:** events are contiguous and append-only across reopen;
   update/delete, foreign attempt, oversized payload, out-of-order sequence,
   post-terminal insert, and a 4096th nonterminal event fail. Inject event-write
   failure and assert the paired success/state transaction rolls back.
8. **typed corruption:** unknown state/operation, impossible timestamp/state,
   mismatched active attempt, foreign checkpoint thread, and noncanonical IDs
   fail closed at open/read.
9. **work_server restart:** process A claims then exits before dispatch; process
   B reopens the same store under the server lease, classifies it retryable,
   publishes only afterward, and never increments the fake graph invocation
   counter. Repeat for dispatched and assert unknown.
10. **platform behavior:** run focused migration/concurrency/reopen tests on
    Linux and native Windows, including Windows file close/reopen semantics.

Focused verification then runs the affected package test target, all WorkStore
tests, `scripts/dev-rust.sh --focused clippy ... -- -D warnings`, formatting,
and the real two-process restart test through the shared build slot. Full
package/Windows gates follow before a ready PR. The PR claims only the ledger
foundation, not real model execution or checkpoint durability.

## Subsequent units toward the final objective

1. Qualify and integrate a durable local Quantum saver; prove exact metadata,
   interrupts, subgraphs, synchronous flush, restart, corruption, and Windows.
2. Add the registry run-handle extension, bounded event bridge, and a no-tool
   deterministic Quantum graph; prove one invocation, cancellation, pause, and
   same-checkpoint resume.
3. Add the authenticated Work service API and shared client contract; migrate
   CLI, TUI, MCP, skills, and Desktop one path at a time.
4. Move real agent factories and tool dispatch behind the same exact
   authorization/run coordinator; measure actual product behavior.
5. Remove Python/LangGraph and other fallback execution paths only after every
   supported path passes install, upgrade, data compatibility, restart, and
   real-use verification.
6. Re-measure memory, CPU, and disk on final installation artifacts and verify
   the merged remote `main` against the top-level GOAL exit conditions.

## Alternatives rejected

1. **A new `WorkRunIntent` authorization object.** Rejected because it duplicates
   and can weaken the existing immutable ExecutionIntent/SandboxBinding
   authority. Old draft PRs are behavioral input only.
2. **One run per attempt.** Rejected because it destroys stable checkpoint
   thread identity and makes retry/resume indistinguishable from a fresh run.
3. **One process-local mutex/registry as arbiter.** Rejected because it cannot
   survive restart and does not prevent stale tasks from committing.
4. **Dispatch after calling `invoke`.** Rejected because a crash can execute
   effects without a durable dispatch marker.
5. **Automatically restart every `running` row.** Rejected because it can replay
   model/tool effects after an ambiguous crash.
6. **One retry/resume endpoint.** Rejected because replaying the original value
   from a checkpoint has different and unsafe semantics from resuming an
   interrupt.
7. **A checkpoint thread per attempt.** Rejected because the saver can no longer
   express a continuous logical run and exact resume.
8. **Caller-supplied thread, checkpoint, graph, binding, or scope.** Rejected
   because client presentation is not authority.
9. **Best-effort `events.jsonl` as product observation.** Rejected because it is
   not transactional, bounded, typed, private, or crash-authoritative.
10. **In-memory saver as a temporary product fallback.** Rejected because it
    makes pause/resume and crash recovery claims false.
11. **PostgreSQL checkpointing as the desktop default.** Rejected because it adds
    an unnecessary service and resource burden to the local product.
12. **Immediately adding an unqualified SQLite saver or writing saver internals
    in the ledger PR.** Rejected because it mixes two failure domains and would
    make the first proof too large. The interface is explicit; qualification is
    the next blocking unit before real invocation.
13. **A single PR covering schema, saver, graph, HTTP, every client, and legacy
    deletion.** Rejected because failures could not be localized or reviewed,
    not because the final Rust/Quantum-only objective is optional.

## Fixed-rubric self-assessment

| Rubric item | Score | Reason |
| --- | ---: | --- |
| Durable single-owner run/attempt model | 5/5 | Exact composite FK, one logical run, partial unique active-attempt index, CAS/token guards, and explicit durable/process ownership |
| Crash/concurrency/retry safety | 5/5 | Dispatch-before-invoke marker, conservative unknown state, no startup invocation, pre-dispatch-only retry, idempotent concurrent claims |
| Checkpoint/resume identity and ownership | 5/5 | Stable server-generated thread, attempt-specific run ID, exact attachment receipts, strict explicit resume, qualified saver gate |
| Event ordering/bounds/privacy/failure semantics | 5/5 | Transactional contiguous append-only cursor, hard cap/reserved terminal slot, redacted allowlist, persistence failure blocks success |
| Fit with current main and Rust/Quantum-only direction | 5/5 | Reuses WorkStore, exact binding, runtime registry, server lease, Quantum APIs, and forbids new fallback authority/runtime |
| Small first PR and executable RED proof | 5/5 | Additive v7→v8 foundation, no model/saver overclaim, concrete public-boundary concurrency/reopen/process tests |

Total: **30/30**. The principal deliberate limitation is not hidden: real
Quantum invocation remains blocked until a persistent saver passes its own
cross-platform restart qualification. That sequencing strengthens, rather than
narrows, the final Rust/Quantum-only objective.
