# Exact-binding daemon Unit 5

Goal: turn the merged immutable OpenShell binding into one guarded, reusable
session runtime that the authenticated Work service can reach and the next
Quantum-dispatch unit can consume. This unit does not execute a Quantum graph or
expose a sandbox tool.

Base: `99470ec5d08eee0ef3df3c7277ba94ff1a8fec4d`.

## Recorded and inferred intent

Entire search found the old `95f54182` exact-name daemon starter,
`c56e460d` post-acquisition guard, `28a493f6` Work binding, and the merged
Unit 4 endpoint wiring. The old commits have no Entire checkpoint transcript.
Their intent is therefore inferred from commit titles and code, not recorded
session history.

The reusable requirements are:

- never derive a second sandbox name from an editable path after a binding has
  been committed;
- bracket every raw daemon startup/readiness command with current admission;
- do not automatically retry an exec whose stream outcome is ambiguous;
- recheck admission after acquiring a daemon client and after a successful
  command before returning success;
- make concurrent attachment converge on one process-local binding;
- allow a service restart to reattach to the same sandbox and the daemon's
  idempotent managed-start identity.

The old `ClaimedWorkRun`, schema v8, `WorkSandboxResolver`, and
`WorkAdmissionSnapshot` types predate the current RoE v5 and immutable
execution-intent/binding ledgers. They are intent references only and must not
be cherry-picked.

## Current boundary

The current Work service can create and read an immutable execution intent,
perform one durable reconciliation step, and persist `SandboxBinding`. No
product caller starts the retained session daemon for that binding. The only
daemon caller is `LocalBindingResolver`, which derives a legacy `dcpt-*` name
from a local path and can provision a sandbox. It cannot be reused for Work.

`OpenShellTransport` already checks a trusted admission before a bridge
request, but it does not recheck after the raw exec completes. The current
`start_managed_daemon` also derives a local name and brackets startup only with
local-file and gateway checks.

## Shapes considered

### A. Internal helper only, rejected

Add a `start_managed_daemon_in_sandbox` helper and leave it without a product
caller. This is easy to test but preserves the actual product gap. It also
gives the next unit no shared owner for the attached transport.

### B. Start the daemon inside the existing admission POST, rejected

Make `POST .../admission` start the daemon after the binding commits. A crash
between the immutable commit and process-local attachment would make an exact
replay return the already-admitted response without restoring the runtime,
unless Unit 4's deliberate replay contract were silently changed. Binding
admission and process attachment are separate idempotency boundaries.

### C. Authenticated runtime attachment with a shared registry, accepted

Add a Work runtime registry to the trusted service configuration and expose a
separate authenticated attachment boundary:

```text
POST /v1/works/{work}/execution-intents/{intent}/runtime
GET  /v1/works/{work}/execution-intents/{intent}/runtime
```

POST requires the exact immutable binding, revalidates host authorization and
the live gateway identity, starts or reuses the managed daemon, constructs the
guarded transport, and retains it in one process-local registry. Concurrent
POSTs share one initialization cell. A cached POST and the future Quantum
acquisition path run a guarded daemon-health request before returning the
binding. GET reads only the process-local registry and immutable WorkStore
identity; it reports `attached`, never `ready`, and never starts a daemon or
contacts OpenShell. The next Quantum unit receives the same registry from
`WorkExecutionRuntime` rather than rebuilding a parallel sandbox client.

## Domain model

`BoundSandboxAuthorization` is a host-only snapshot returned by WorkStore. It
contains the exact immutable intent and binding, canonical workspace path,
approved RoE bytes, the single injected UTC clock sample used to build it, and
the half-open authorization interval `[authorized_from, expires_at)` that
contains that sample. Construction proves:

- Work, intent, reconciliation and binding identities agree;
- the RoE approval, latest candidate, completed intake turn and published
  bytes still match the immutable intent;
- the current instant is authorized and not blacked out;
- the protected workspace path and published bytes are unchanged;
- the recomputed binding digest equals the immutable receipt.

Authorization interval construction is an executable contract:

1. Parse every authorized and blackout endpoint as UTC. Reject a missing,
   malformed, non-finite, or reversed interval; every interval is `[start,end)`
   with `start < end`.
2. Sort authorized intervals by `(start,end)` and merge them transitively when
   the next `start <= current end`. Sort and merge blackout intervals by the
   same rule, so overlapping, nested and touching blackouts form one gap.
3. Subtract the merged blackouts from the merged authorized intervals. This
   produces disjoint effective authorization components. A blackout affects
   only its intersection with an authorized interval; its end becomes the next
   component's start and its start becomes the previous component's end.
4. Sample `now` exactly once for this snapshot and select the one effective
   component satisfying `start <= now < end`. No containing component is
   `AuthorizationNotLive`. A blackout start is unauthorized; its exact end may
   be authorized only as the start of a new component.
5. Set `authorized_from` and `expires_at` to that component's exact endpoints
   and require `now < expires_at`. Exact endpoints are never rounded or
   extended.

This is not a synthetic lease. `[authorized_from, expires_at)` is part of the
admission continuity identity. Unit tests cover overlap, nesting, transitively
touching authorization and blackout intervals, exact start/end points,
malformed and reversed intervals, components on both sides of a blackout, and
a blackout that begins during gateway I/O.

`WorkAdmissionSource` owns:

- `WorkStore`;
- `OpenShellClient`;
- the exact expected `SandboxBinding` and compiled policy;
- an `OpenShellAdmission` receipt whose identity is derived from the binding
  and whose expiry comes from WorkStore authorization.

Each attachment observation and current read is linearized as:

```text
host snapshot A
  -> complete observation-only gateway verification
  -> host snapshot B
```

The two snapshots must have the same Work, intent, binding, canonical path,
approved RoE bytes and hash, policy identity, and authorization interval.
Snapshot B must still satisfy `sampled_at < expires_at`. The complete effective
authorization component must be identical in A, B and the held receipt. The
gateway verifier requires the exact workspace/sandbox identity and exactly
`Ready`; `Completed` is not runnable. It cannot provision, update, start, stop,
or delete a gateway resource. A Work-source receipt is never renewed beyond
its original effective component. At expiry or after a component change the
guard closes, the exact registry cell is evicted, and a later explicit POST
must create a new source and cell. Any changed identity closes admission.

`WorkRuntimeRegistry` owns one cache entry per exact
`(work_id, intent_id, binding_digest, runtime_generation)`. Its value is a
`WorkRuntimeBinding` containing the source, transport and daemon client. A
failed initialization is not cached. Concurrent cache misses share the same
initialization cell and only one cell may be published for the exact key.

A successful cached POST or future Quantum acquisition performs the complete
two-snapshot observation and one guarded `/healthz` request. If the source is
closed or expired, the daemon is dead, health has an ambiguous outcome, or any
identity has changed, the caller compare-and-removes only the exact cell it
observed and closes its transport. It returns the typed failure. It does not
start again in the same request. A later explicit POST may install a fresh
cell and invoke the image's idempotent managed-start. This prevents an expired
guard from becoming a permanently unusable cached binding and prevents an
ambiguous command from being replayed implicitly. The registry never
provisions or names resources.

## Exact gateway verification

The source reconstructs the expected Work sandbox target from trusted
authorization and the immutable binding. It checks:

- exact workspace and sandbox names, IDs and Work/intent/owner labels;
- exact pinned image evidence;
- exact binding digest;
- ready runtime generation;
- effective policy version and SHA-256;
- compiled policy equality and loaded acknowledgement.

The shared portion of reconciliation is factored into pure target construction
and complete observation comparison. Attachment calls a new observation-only
verifier rather than the reconciliation runner. The attach verifier requires
exactly `SandboxPhase::Ready`; the reconciliation predicate that also accepts
`Completed` is not reused. No caller-supplied workspace, sandbox, image,
policy, digest or token is accepted.

The two host snapshots bracket the complete gateway read, including workspace,
sandbox, image, labels, runtime phase/generation, effective policy and ACK.
Publication, path, interval or RoE drift between snapshots fails before any
exec. Tests inject each drift during gateway I/O and prove zero exec calls.

## Typed error boundary

No attach decision or HTTP status is selected from an error string. Store,
source, daemon and registry return one `RuntimeAttachError` algebra:

- `Missing(Work | Intent | Binding)`;
- `Conflict(PathIntent | BindingIdentity | GatewayIdentity | Image | Policy |
  RuntimePhase | DaemonProtocol)`;
- `AuthorizationNotLive`;
- `GatewayUnavailable`;
- `AmbiguousExecOutcome`;
- `StorageUnavailable`;
- `NotConfigured`;
- `NotAttached`.

External SDK and store strings are captured only as bounded internal causes at
their adapters. Deterministic identity, image, policy, non-Ready phase, exact
exit and daemon-protocol failures become `Conflict`. Gateway observation or
raw-client acquisition/connect/authentication failure before `exec_sandbox` is
invoked becomes `GatewayUnavailable` with zero exec. Any RPC status, including
authentication, timeout, stream failure or missing exit after
`exec_sandbox` is invoked becomes `AmbiguousExecOutcome`. Database,
filesystem, invalid stored state, clock and initialization-cancellation
failures become `StorageUnavailable`; HTTP preserves the existing bounded
`500 storage_error` response and never exposes the internal cause.

## Daemon and transport guard

`start_managed_daemon_in_sandbox` accepts only the exact stored names, approved
RoE bytes/hash and an async guard. Each raw managed-start and health command:

1. verifies current WorkStore and gateway admission;
2. performs exactly one raw exec attempt;
3. verifies admission again;
4. returns command success only when the post-check succeeds.

The command algorithm is exact. A failed pre-check or raw-client
acquisition/connect/authentication failure returns before dispatch with zero
exec. Invocation of `exec_sandbox` is the dispatch boundary. After dispatch,
the post-check always runs. Any RPC authentication status, timeout, stream
failure or missing exit produces `AmbiguousExecOutcome`; that original error
wins even if the post-check also fails. When an exact exit was observed, a
failing post-check wins and no response is exposed. Only after a successful
post-check is an exact nonzero exit or malformed payload classified as a
deterministic `Conflict(DaemonProtocol)`. A later explicit POST may invoke the
image's locked, idempotent managed-start again, which returns the existing
daemon identity when startup actually succeeded. No loop automatically replays
the ambiguous command.

`OpenShellTransport::request` receives the same pre/exec/post algorithm and
error precedence. A successful bridge response is hidden if admission changed
while it ran. An ambiguous bridge failure remains
`AmbiguousExecOutcome` and is never replayed.

## HTTP contract

`POST .../runtime` accepts only an empty body. Authentication and the existing
body bound run before attachment.

- `200`: the exact runtime is attached and currently verified, including a
  cached replay;
- `404`: Work, intent or immutable binding is absent;
- `409`: deterministic path/intent, stored identity, image, policy, phase or
  daemon-protocol conflict requires operator attention;
- `412`: current RoE authorization is not live;
- `503 execution_not_configured`: this service has no OpenShell runtime
  registry;
- `503 gateway_unavailable`: the exact live runtime cannot be observed;
- `503 execution_outcome_unknown`: a raw command may have executed but its
  result cannot be proved;
- `500 storage_error`: host state, clock or registry initialization failed;
  the response contains no internal cause.

The response contains only Work ID, intent ID, binding digest and
`state = "ready"`; it does not expose a PID, owner nonce, gateway token or tool
capability.

`GET .../runtime` is side-effect free. It returns `state = "attached"` only
when the exact entry is present in this service process and its immutable
WorkStore binding still matches. It makes no liveness claim. An absent entry
returns `404 runtime_not_attached`; it does not infer readiness from a possibly
surviving sandbox daemon. POST is the only endpoint that can return
`state = "ready"` after current authorization, exact gateway observation and
guarded daemon health all succeed.

## Verification

1. Failing public HTTP tests prove the runtime route is absent before
   implementation and that nonempty bodies/authentication fail before calls.
2. WorkStore tests cover the exact interval algorithm: overlap, nesting,
   touching, endpoints, malformed/reversed intervals, `[00,10)` minus
   `[04,05)` producing `[00,04)` and `[05,10)`, merged touching blackouts,
   binding/intent mismatch, changed published bytes and exact replay.
3. Attach-source tests prove snapshot A/gateway/snapshot B ordering, exact
   `Ready` phase, drift and blackout during gateway I/O, and zero exec on every
   failed observation. `Completed` is explicitly rejected.
4. Registry tests prove concurrent convergence, failed-initialization retry,
   guarded cached health, exact-cell compare-and-remove, closed/expired/dead
   eviction, a pre-blackout transport rejecting its first post-blackout call
   with zero exec, later explicit reattachment, no same-request restart, exact
   names and no use of `LocalBindingResolver`.
5. Daemon/transport tests prove pre-exec refusal, unconditional post-check,
   unknown-outcome precedence, deterministic protocol classification and no
   automatic replay. They inject authority change during acquisition,
   pre-dispatch authentication failure, RPC authentication after invocation,
   stream failure, timeout and post-check failure, asserting exact errors and
   call counts. HTTP tests exhaustively assert the typed status/error-code table
   including bounded storage failure without matching messages.
6. A retained OpenShell 0.1.12 HTTP test admits one binding, attaches the
   runtime, executes health through the guarded transport, restarts the Work
   service with endpoint-only configuration, reattaches to the same binding and
   daemon identity, and deletes only exact labeled resources. Final owned
   inventory is zero.
7. Run focused and full Linux package tests, all-target Clippy with warnings
   denied, formatting, native Windows store/service tests, and independent
   exact-head correctness and no-comments reviews.

## Explicit exclusions

- no Quantum graph construction or invocation;
- no model request or agent tool dispatch;
- no run event/checkpoint/terminal state schema;
- no background scheduler, automatic retry loop or startup sweep;
- no sandbox retirement or deletion;
- no desktop/TUI rendering;
- no legacy local-binding removal in this unit;
- no `CHAGELOG.md` edit in the feature PR.

## Stale PR mapping

- `95f54182`, `c56e460d` and `28a493f6` contribute the guarded exact-name
  intent but not their old types or migrations.
- Draft #1418 and #1421-#1430 remain open until current-main replacements land
  for durable run events, Quantum checkpoint ownership, graph/tools, terminal
  state and desktop Start.
- Draft #1412 remains a later retirement unit.

## Accepted deviations

None. The first independent architecture review rejected cached readiness,
single-snapshot gateway observation, implicit interval math and string error
classification. The second review found that a past blackout did not split the
authorization epoch and that pre-dispatch authentication and post-dispatch
ambiguity were not separated. This revision subtracts merged blackouts into
effective connected components, forbids Work-source renewal across components,
defines the dispatch boundary and retains bounded storage failures. A new
independent architecture verdict must accept the saved shape before
implementation.
