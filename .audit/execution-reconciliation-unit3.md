# Execution reconciliation Unit 3

Goal: turn a durable Rust execution intent into exactly one verified OpenShell
sandbox binding per Work. This unit stops before HTTP orchestration, Quantum
dispatch, daemon attachment, and tool execution.

Base: `015e7db9acbe20b5e11e67dc99770e43ef53d3ba`.

## Invariants

- The trusted WorkStore owns intent, reconciliation state, attempt identity,
  and the immutable binding receipt.
- The OpenShell boundary owns authenticated inventory, idempotent external
  mutations, readiness, effective-policy observation, and image evidence.
- A mutation uses the persisted reconciliation attempt UUID. The pinned SDK's
  high-level create methods are not used because they send an empty
  `request_id`.
- Each Work has one deterministic 19-character workspace name and one
  deterministic 19-character sandbox name. Every inventory page and every
  entry in the selected workspace counts. Foreign or duplicate state fails
  closed.
- Live authorization and owned path evidence are checked before the first
  external mutation and again before the binding transaction commits.
- A timeout or unavailable response leaves the same attempt reconciling across
  request and process retries. A retry uses the same UUID and observes
  inventory before deciding whether to create. It never rotates an uncertain
  external mutation to a new request ID. Identity, policy, image, or
  multiplicity contradictions become a typed needs-attention reason.
- Inserting an exact immutable binding receipt is the only admitted state
  transition. No code in this unit can dispatch a Quantum run.

## Shapes considered

### A. Concrete monolithic reconciler

`WorkSandboxReconciler` would hold `WorkStore`, `OpenShellClient`, policy
options, and image configuration. One method would read database state, mutate
OpenShell, and write the binding. It has fewer surface types, but store CAS,
external ambiguity, and gateway behavior can only be tested together. It also
makes retry ownership and permanent-versus-transient failure implicit.

### B. Typed claim, external boundary, typed receipt

The WorkStore exposes a typed reconciliation claim or an already-admitted
binding. A small generic OpenShell boundary consumes the claim and returns an
observed receipt or a typed failure. The coordinator commits the receipt with
the exact claim token. Store behavior and external behavior are independently
testable, while the live test exercises the composition.

Accepted shape: B. Each state has one owner, the persisted attempt identity is
visible at the boundary, and crash recovery can replay the same operation
without reconstructing hidden state. An independent read-only architect
reviewed the current v6 store, pinned OpenShell proto and stale reference
commits and selected the same shape. No implementation deviation is accepted
yet.

## Planned data shapes

- `SandboxReconciliationClaim`: immutable intent, canonical workspace path,
  canonical attempt UUID, and reconciliation state owned by one Work. The
  first `pending` claim replaces the legacy internal `attempt-<uuid>` seed with
  the canonical UUID sent to OpenShell. A `reconciling` retry retains it.
- `WorkSandboxTarget`: deterministic names, owner labels, pinned image, full
  binding digest, compiled policy, and the same request UUID.
- `SandboxBinding`: immutable workspace/sandbox IDs and names, runtime
  generation, effective policy version/hash, exact image evidence, binding
  digest, and admission timestamp.
- `ReconcileFailure`: retryable transport/unknown outcome, authorization not
  live, or a stable needs-attention reason code.

## State transitions

`pending -> reconciling` is a WorkStore CAS that installs a canonical mutation
UUID. `reconciling -> reconciling` is an idempotent retry with the same token,
including after process restart. `reconciling -> admitted` occurs only by
inserting the immutable binding receipt in a transaction. `reconciling ->
needs_attention` requires a stable reason code. `admitted` is terminal and an
exact replay returns the stored binding. Automatic startup requeue is rejected
because changing the request UUID after an ambiguous outcome could duplicate a
still-running admitted mutation.

The target names are `dw-` and `ds-` followed by the first 80 SHA-256 bits of
the canonical Work ID plus owner nonce, encoded as 16 lowercase base32
characters. Both names are 19 characters and satisfy the observed OpenShell
limit. Longer historical `dcpt-<uuid>` names are rejected.

The pre-existing `sandbox_binding_digest(canonical_path, policy_hash,
approval_hash)` remains the create-time `decepticon-binding` label and the
stored binding digest because live admission already verifies that exact
contract. Observed sandbox ID and runtime generation remain separate immutable
receipt fields. `image_evidence` may contain only the exact digest-pinned image
request observed back from the sandbox spec; it is not described as a resolved
driver image digest.

## Verification boundary

- Failing-first store tests cover concurrency, replay, expiry between external
  work and commit, exact receipt idempotency, and reason-code CAS.
- Failing-first boundary tests cover 19-character names, owner labels, complete
  inventory classification, raw request IDs, exact image, and ambiguous
  mutation outcomes.
- The focused Rust suites, Clippy with warnings denied, fmt, and diff check run
  through `scripts/dev-rust.sh`.
- An isolated live test uses the retained pinned OpenShell 0.1.12 gateway and
  digest-pinned verified Decepticon sandbox image. It must create, replay,
  verify, bind, and clean its own resources with empty final owned inventory.
- Native Windows covers WorkStore transitions and request construction. The
  OpenShell Docker gateway live path remains a Linux integration boundary.

## Implementation status

Implemented in ordered TDD commits without HTTP, scheduler, daemon, tool, or
Quantum dispatch wiring.

- RED commit `8255783a` added the public
  WorkStore reconciliation contract. The focused test failed with 12 expected
  missing-type and missing-method compiler errors.
- The existing `sandbox_binding_digest` is a 52-character lowercase RFC 4648
  base32 value, while schema v6 admitted only 64-character lowercase hex. The
  measured incompatibility required schema v7. Its rebuild preserves legacy
  v6 hex receipts, accepts exact `a-z2-7` base32 receipts, preserves both
  composite foreign keys and restores the exact immutable/admission triggers.
- Pending claims install one canonical UUID. Reconciling claims, including
  reopened stores after an unknown create outcome, retain that UUID. No path
  in this unit automatically requeues or rotates the attempt.
- The raw authenticated OpenShell adapter drains all pagination tokens, rejects
  repeats, and places the persisted UUID in both create request messages.
- `WorkSandboxTarget` obtains both deterministic resource names from the
  durable claim's `resource_names()` contract; create and binding commit do not
  carry a second name algorithm.
- OpenShell 0.1.12 reports `Ready` for a running sandbox and `Completed` for a
  successful final main-process exit. RED commits `4cc169a8` and `243d07cb`
  exposed the coordinator and admission disagreement. One shared predicate now
  accepts both successful phases for immutable binding and exact replay; only
  `Ready` denotes a currently running sandbox. Error, deleting, stopped, and
  unknown inventory still fails closed.

Measured Linux verification at the implementation head before the live-test
follow-up:

- `work_execution_reconciliation`: 6 passed, 0 failed.
- Work reconciliation module tests: 3 passed, 0 failed.
- Existing `work_execution_intent`: 14 passed, 0 failed.
- Expiry-before-binding private regression: 1 passed, 0 failed.
- Full `decepticon-quantum-runtime` package: 623 passed, 21 intentionally
  ignored, 0 failed; all doctests passed.
- Clippy for all targets with `-D warnings`: passed with no new lint
  suppression; one narrow test-module allow is inherited unchanged from base.
- `cargo fmt --check` and `git diff --check`: recorded after the final audit
  update.

## Live composition follow-up

RED commit `39438909` added the ignored,
environment-gated public composition test. It authenticates to the retained
OpenShell 0.1.12 gateway, creates one approved temporary Work, claims the
durable reconciliation, creates and verifies the deterministic resources,
commits the immutable binding, proves admitted replay makes no owned-resource
change, and deletes only resources whose exact names and labels match the
claim. Every post-mutation error path returns through cleanup; the test polls
until its owned workspace and sandbox inventory is empty.

The hourly storage cleanup at `2026-12-21T18:01:36+09:00` deleted the earlier
verified image manifest `sha256:ec8607066cb8bcd43c81da808a096409aa6419a3c17bad600a86aeb00e836ddc`
and both OpenShell 0.1.12 support images because no stopped container retained
them. The exact deleted blobs were no longer locally addressable. Rebuilding
the original locked source commit `d0dc70f05cfa2e5bd150e6584d84b771d0fa9329`
with the recovered original command was fully cache-hit and took 45.00 seconds,
but correctly produced a new immutable manifest because BuildKit regenerated
image and attestation creation metadata. No old digest was aliased.

The replacement was explicitly promoted as
`decepticon-sandbox-vulnresearch-d0dc70f0@sha256:2c6fd009b6b29128f998fc952c9925a825aded138efc850d7478a569f1603ee3`.
Its ID and RepoDigest match, its installed scanner help command passes, and
stopped retention containers protect it plus the exact official supervisor
`sha256:3750e2cb0dfda4b7985cec1e3975520174483b42561517a6971d838c1f47916f`
and sandbox runtime
`sha256:df6123b3de3b546e669165facec25e66fd949da08ba458effb90e48746f20362`.
The retention receipt is
`~/.local/state/storage-maintenance/decepticon-unit3-image-retention-20261221.json`.

The final live test passed `1/1` in 7.41 seconds. It bound workspace
`dw-5meqpy3r6ykw2xtl` (`600c5803-b7bd-4883-bb2c-af752d6d8100`) and sandbox
`ds-5meqpy3r6ykw2xtl` (`f00d8330-1180-446d-86fc-58953d3486d4`), reported
`elapsed_ms=7306`, returned the identical stored binding on replay, and proved
`final_owned_inventory=0`. The retained gateway and all three retention
containers remain for independent review; task-created Work data used a
temporary directory and was dropped with the test.

Final Linux gates after the follow-up:

- Full package: 625 passed, 22 intentionally ignored, 0 failed; doctests
  passed.
- Reconciliation integration: 7 passed, 1 live test ignored in the normal
  run; the exact ignored live test separately passed 1/1.
- Admission module: 7 passed, 1 unrelated live test ignored.
- Existing execution intent: 14 passed; WorkStore: 21 passed.
- All-target Clippy with `-D warnings`, `cargo fmt --check`, and
  `git diff --check`: passed.

Native Windows MSVC Rust 1.100.1 then reused the retained target with one job
and incremental compilation disabled. `work_execution_reconciliation` passed
7/7 with the live Docker test intentionally ignored on Windows; the focused
Completed-runtime admission regression passed 1/1, and Windows library Clippy
passed with `-D warnings`. The retained hashes and measured cleanup are recorded
in `~/.local/state/storage-maintenance/decepticon-unit3-windows-cleanup-20261221.md`.
Independent exact-head review remains pending. This unit still does not wire
HTTP reconciliation, background scheduling, daemon attachment, tool execution,
or Quantum dispatch.
