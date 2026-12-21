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

