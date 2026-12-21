# Execution reconciliation HTTP Unit 4

Goal: make the merged durable OpenShell reconciliation reachable through the
authenticated Work product service without attaching the retained sandbox
daemon, exposing tools, or starting a Quantum run.

Base: `604b96aca82df208435d06700bb525d83e8c8908`.

## Base boundary

Before this unit, Unit 2 recorded and read one immutable execution intent
through the authenticated Work service. Unit 3 turned that intent into one
immutable OpenShell binding when a trusted Rust caller invoked
`claim_sandbox_reconciliation` and `reconcile_once`. No product process invoked
that composition at the saved base, so the Work service reported a valid intent
while leaving its durable reconciliation permanently pending.

The legacy `LocalBindingResolver` is not the missing caller. It derives the old
`dcpt-*` sandbox name from a local path and policy hashes, may provision a new
sandbox, and starts the retained daemon before constructing its admission
source. Reusing it for Work would create a second resource identity beside the
Unit 3 `dw-*` and `ds-*` binding.

## Shapes considered

### A. Authenticated one-step reconciliation, accepted

Extend the existing Work execution configuration with an optional trusted
OpenShell reconciliation driver. Add authenticated POST and side-effect-free
GET routes for the current intent's admission. POST verifies the Work and exact
intent path, claims or replays the durable reconciliation, performs at most one
`reconcile_once` step, and projects the stored state. A retryable or unknown
gateway outcome remains `reconciling` with the same persisted attempt UUID. The
HTTP status distinguishes observable progress from a gateway failure. GET only
reads the reconciliation row.

This closes the first missing product boundary while preserving the Unit 3
state machine and raw request replay contract. The service does not invent a
scheduler state, resource name, retry token, or binding receipt.

### B. Exact-binding daemon attachment before orchestration, rejected for this unit

Build a Work-specific admission source from `SandboxBinding`, start the managed
daemon in the exact `ds-*` sandbox, and create `OpenShellTransport`. This is the
next execution boundary, but current product code cannot first produce the
binding it requires. Shipping an unattached helper would add another test-only
island and would not move the supported product path toward Quantum dispatch.
It follows this unit after the product can reach `admitted`.

The daemon unit must still use the useful intent from the stale
`feat/chat-work-guarded-daemon-starter` branch: accept the exact stored sandbox
identity, bracket each raw command with current admission checks, never replay
an ambiguous exec, and recheck after readiness. Its old Work schema, name
derivation, provisioning, and run-claim types are not reusable.

## Data shape and ownership

- `WorkExecutionRuntime` is trusted process configuration. It owns an optional
  validated `PinnedSandboxImage` for new intent creation and an optional
  `ReconciliationRunner` built from an authenticated `OpenShellClient`.
  Environment parsing and gateway connection stay in `work_server`; JSON never
  selects the image, endpoint, workspace, sandbox, or retry identity.
- `ReconciliationRunner` accepts a cloned `WorkStore` and the exact
  `SandboxReconciliationClaim`, constructs `OpenShellWorkBoundary`, and calls
  `reconcile_once`. It does not retain mutable reconciliation state outside
  WorkStore.
- `ReconcileRetryReason` replaces the string retry reason in Unit 3. Observable
  progress and gateway failure are exhaustive variants. HTTP does not match
  error strings to decide a status.
- `SandboxAdmissionView` projects only `work_id`, `intent_id`, durable state,
  bounded `reason_code`, and timestamps from `SandboxReconciliation`. It does
  not expose the owner nonce or treat workspace/sandbox IDs as client authority.
- WorkStore remains the sole owner of pending, reconciling, admitted and
  needs-attention state. OpenShell remains the sole owner of live resource
  identity and effective-policy observations.

Routes:

```text
POST /v1/works/{work}/execution-intents/{intent}/admission
GET  /v1/works/{work}/execution-intents/{intent}/admission
```

The path's intent ID must equal the reconciliation's current immutable intent.
A stale or competing ID is a conflict, not an alias for the current run.

The runner seam is:

```rust
type ReconciliationRunner = Arc<
    dyn Fn(
            WorkStore,
            SandboxReconciliationClaim,
        ) -> BoxFuture<'static, Result<ReconcileOutcome, WorkStoreError>>
        + Send
        + Sync,
>;
```

## Status and retry contract

- `200` means the immutable binding is admitted, including exact replay.
- `202` means the durable state remains pending or reconciling because the
  workspace, sandbox, or ready runtime has not appeared yet.
- `404` means no Work or execution reconciliation exists.
- `409` means the path conflicts with the current intent or the durable state
  requires operator attention.
- `412` means the authorization window is no longer live.
- `503 execution_not_configured` means this process has no reconciliation
  driver. It mutates no WorkStore or OpenShell state.
- `503 gateway_unavailable` means authentication, inventory, creation, or its
  outcome is unavailable. The durable attempt remains reconciling with the same
  token and names.

Authentication and the existing body bound run before the handler. POST accepts
only an empty body. A nonempty body returns `400 invalid_input` before a claim or
external call. GET never contacts OpenShell, recompiles policy, claims a task,
or changes timestamps. An admitted replay returns `200` before checking for a
runner or the current authorization window and performs no external call.

## Process configuration

`work_server` parses `DECEPTICON_OPENSHELL_ENDPOINT` once. A configured endpoint
connects to the gateway and installs one runner shared by TCP and same-user local
transports. A nonempty invalid or unhealthy endpoint fails startup. A pinned
image without an endpoint preserves Unit 2 intent creation but returns `503` for
admission. An endpoint without a current image can resume an existing intent
because the intent owns its immutable pinned image. It cannot create a new
intent. No request-time environment read is allowed.

## RED behavior and real-artifact verification

1. Public authenticated HTTP behavior records a live approved Work and intent,
   then proves the new POST/GET routes are absent before implementation.
2. A scripted runner proves exact intent matching, one-step dispatch, admitted
   replay without another dispatch, progress `202`, gateway failure `503`,
   attention `409`, expired `412`, unconfigured `503` without claim mutation,
   authentication before side effects, nonempty-body rejection, and GET with
   zero runner calls.
3. Two concurrent POSTs must retain the same durable attempt UUID and converge
   on one binding and one resource identity.
4. Binary tests prove invalid image, endpoint and Unix non-UTF-8 endpoint
   configuration fails before serving. Source wiring parses configuration once;
   transport tests prove the injected runtime is shared by TCP and local
   transports.
5. The retained OpenShell 0.1.12 live test drives the real HTTP POST until
   admitted, reads the same status with GET, replays POST without changing the
   exact binding or owned inventory, restarts the Work service with an endpoint
   and no current image, and replays the admitted POST with no external change.
   It deletes only its exact labeled resources. Final owned inventory must be
   empty.
6. Run focused and full Linux package tests, all-target Clippy with warnings
   denied, formatting, native Windows HTTP/state tests, and independent
   exact-head correctness and no-comments reviews.

## Explicit exclusions

- no daemon startup, `OpenShellTransport`, sandbox tools, Quantum graph or run;
- no background scheduler, automatic retry loop, retry backoff or startup sweep;
- no retirement, reapproval generation, resource deletion or stale recovery;
- no caller-supplied image, endpoint, workspace, sandbox name, policy or token;
- no reuse of the legacy path-derived provisioning resolver;
- no `CHAGELOG.md` edit in this feature PR. The merged metadata is synchronized
  mechanically in a separate reviewed PR.

## Stale PR mapping

- Closed #1540 is already replaced by merged Units 1 and 2.
- Stale `1fd7593e` provisioning is superseded by Unit 3. This unit calls the
  current binding implementation instead of cherry-picking it.
- Stale `95f54182` guarded exact-name daemon startup and `28a493f6` Work daemon
  attachment belong to the next exact-binding daemon unit.
- Stale `f91c7a81` and `0d52b5f9` use the old run-claim and schema v8 model. This
  unit must not reintroduce those types.
- #1418 and #1421 through #1430 remain open until current-main replacements
  land for exact-binding daemon attachment, run events/checkpoints, Quantum
  graph/tool ownership, terminal state and desktop Start. None is merged or
  closed merely because this route exists.

## Accepted deviations

None. Update this section only when an independent review accepts a deviation
from the saved shape and records its rationale.

## Implementation evidence

Implementation commits, in order:

- `1350c2c2` records the public RED contract. The focused test returned `404`
  for the absent admission route where `503 execution_not_configured` was
  required.
- `27ddb9db` adds the typed retry contract, trusted execution runtime, admission
  view and authenticated POST/GET orchestration.
- `e8d8016d` covers request ordering, exact-intent conflicts, progress, gateway
  failure, attention, authorization expiry, GET, binding and replay behavior.
- `17d77e7a` parses and health-checks one OpenShell endpoint at process startup,
  shares one runtime across TCP and same-user local transports, and covers
  concurrent convergence and invalid endpoint startup.
- `87e18e8c`, `4980eed6` and `2e27bab6` add retained-gateway HTTP verification,
  lint-clean unconditional cleanup, and the missing-Work boundary assertion.
- `2dcb0f39` and `a2a3aedb` prove and correct the attention response: POST now
  returns the durable bounded admission view at `409`, and a replay needs no
  runner or external call. The concurrent test also proves both claims share
  one attempt UUID, resource names, response and stored binding.
- `3ba35c1a` and `c4a14859` prove and correct transport classification before
  stringification. Deadline and authentication failures are typed gateway
  retries, while a successful but mismatched policy observation remains an
  operator-attention failure.
- `3ddf0b88` moves the concrete OpenShell runner factory to the sandbox
  reconciliation boundary; `ff2111c6` releases the test claim snapshot before
  asynchronous store reads.
- `e0838d8d` removes the superseded image-only router wrapper and proves a Unix
  non-UTF-8 endpoint value fails before the binary serves.

Measured Linux verification:

- `work_service_local`: 26 passed, 0 failed.
- `work_execution_reconciliation`: 7 passed, 0 failed, 2 ignored during the
  normal package gate.
- retained OpenShell 0.1.12 HTTP test: 1 passed in 9.20 seconds. It admitted,
  read, restarted with an endpoint and no image, replayed without inventory
  change, and cleaned workspace `dw-267fjyj7keia5ua7` (ID
  `4cb52092-1b49-480d-a8e5-cb33207d0332`) and sandbox
  `ds-267fjyj7keia5ua7` (ID `8ba946fa-438a-42ba-ab05-fea70e55d866`); final
  owned inventory was zero.
- full `decepticon-quantum-runtime` package test command exited successfully;
  its library target reported 495 passed and 16 ignored, and every binary,
  integration and doc-test target completed without failure.
- all-target Clippy with `-D warnings`, formatting and `git diff --check` pass.
- native Windows Rust 1.100.1 passed `work_service_local` 20/20, including the
  named-pipe product transport, and reconciliation 7/7 with the two declared
  live gateway tests ignored. The retained target is
  `C:\Users\catow\AppData\Local\decepticon-quantum-target`.
- after Windows verification, four superseded crate-local hashes were removed
  under the shared build lock while current hashes and shared dependencies were
  retained. C: free space recovered from 5,324,726,272 to 5,604,663,296 bytes;
  the receipt is
  `~/.local/state/storage-maintenance/decepticon-unit4-windows-cleanup-20261221.md`.

Independent correctness and no-comments reviews passed on source-and-test head
`5845896a6d5b2259549fb54146b829a3ac6b51cb` with no remaining finding, dead
API, suppression, or unsupported evidence claim. This publication-only audit
correction changes no production or test source. No GitHub Actions result is
claimed before the PR exists.
