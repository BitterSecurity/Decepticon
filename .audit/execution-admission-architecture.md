# Rust execution intent and OpenShell admission architecture

## Goal and base

Reconstruct stale draft PR #1540 on `main@5c02284eb3074067c5ef06eb6028d3f5b72d7baa`. The unit records one immutable operator execution intent for an approved Work, converges one Work-owned OpenShell workspace and one born-confined sandbox after crashes and ambiguous RPC results, and commits one immutable verified binding. It exposes no Quantum run or target-facing execution.

## Arena decision

Two independent designs were scored against ownership, retry safety, authorization freshness, isolation, client compatibility, and verifiability. Candidate A scored 27/30 and Candidate B 25/30. A is the base because immutable intent, mutable reconciliation and immutable binding are the three facts required by this unit. Graft B's per-Work workspace reconciliation and stable status vocabulary. Reject B's additional desire table because its values are derived from intent plus product configuration. Defer persistent `/sandbox` storage attestation, retirement, generations and caller migration because each has a separate failure and rollback boundary.

The model-family cross-check was unavailable because configured pstack roles inherit the parent model. The independent judge instead verified both candidates against current main and pinned OpenShell source `2b9b535669d7348d109ca3193a8114eb30d53435`.

## Ownership

| State | Sole owner |
| --- | --- |
| Work, approved RoE, immutable intent, reconciliation projection, accepted binding | WorkStore v6 |
| Saga scheduling and retry classification | the leased per-home Work service |
| live workspace and sandbox identity, labels, generation and effective policy | OpenShell gateway |
| request/retry presentation | shared local HTTP contract used by desktop, TUI and CLI |

`WorkState::Approved` remains the RoE lifecycle state. Execution admission is orthogonal and must not overload it.

## Durable domain

1. `execution_intents` is immutable and unique per Work. It binds the client request, Work owner nonce, exact candidate/version, turn/sequence, operator action, RoE and compiled-policy digests, and the product-owned pinned image reference supplied by the trusted service configuration.
2. `sandbox_reconciliations` is mutable. It owns `pending`, `reconciling`, `admitted`, or `needs_attention`, an attempt token, bounded reason code and timestamps.
3. `sandbox_bindings` is immutable and unique per Work and intent. It records the observed workspace ID/name, sandbox ID/name, runtime generation, effective policy version/hash, image evidence available from the trusted observer, binding digest and admission time.

All identifiers and digests are parsed into validated types at transport or gateway boundaries. The binding digest covers Work ID, owner nonce, intent ID, workspace identity, sandbox identity, RoE, policy and pinned image.

Schema v6 is additive. A v5 upgrade creates empty execution tables and preserves all existing Work, message, draft, intake, candidate, approval and publication bytes. Immutable intent/binding triggers prohibit ordinary update and delete while the Work exists. Verification checks columns, triggers, foreign keys, state/receipt consistency and digest formats. Older binaries intentionally refuse v6.

## Intent transaction

`claim_execution_intent` uses `BEGIN IMMEDIATE` and no network I/O. Its public request has no caller timestamp or sandbox image. The trusted service supplies a validated `PinnedSandboxImage`; the store samples system UTC before asynchronous preflight and samples it again immediately before the final authorization check and commit. An exact existing request is returned before live-window validation and independently of current product image configuration so a lost response can be recovered after expiry or an upgrade, but this never grants admission. A new intent requires:

- `WorkState::Approved` and publication state `approved`;
- exact latest candidate/version, turn/sequence, operator action and both displayed digests;
- immutable approval bytes equal candidate bytes and current `plan/roe.json` bytes;
- no unresolved or newer intake turn;
- policy recompilation equal to the approved policy digest;
- current time inside an authorized window and outside blackout;
- no competing intent.

The transaction inserts the immutable intent and `pending` reconciliation together.

## Reconciliation state machine

```text
no intent -> pending -> reconciling -> admitted
                         |    |
                         |    +-> needs_attention for foreign, duplicate or immutable mismatch
                         +------> reconciling/pending for unknown or retryable gateway outcome
```

The Work service lease proves one cooperating process owns scheduling. SQLite attempt-token compare-and-swap prevents stale tasks from committing. No database transaction spans network I/O. Restart turns a dead owner's `reconciling` row into a new attempt only after the new process holds the lease, then performs complete inventory before any create.

## Work-owned OpenShell topology

- workspace name: `dw-<16 lowercase RFC4648 base32 characters>` derived from the first 80 bits of SHA-256 over canonical Work UUID bytes;
- sandbox name: `dcpt-<canonical Work UUID>`;
- labels bind Work ID, owner nonce, intent ID and binding digest;
- create request IDs are stable UUIDs derived from the durable intent and resource kind;
- sandbox is created with the exact compiled policy and pinned image in the initial request.

The coordinator consumes every workspace page. Zero exact matches permits one create after a fresh authorization check. One exact name and label set is adopted. Foreign, duplicate or mismatched resources move to `needs_attention`. A timeout or disconnect has unknown outcome and is followed by full inventory, never a second random name. The same rules apply to every sandbox page within the Work workspace.

After Ready, verify stable workspace and sandbox IDs before and after effective policy observation, runtime generation, loaded policy acknowledgement, non-root identity, exact labels and available trusted image evidence. Run a second complete inventory and a new authorization snapshot before inserting the binding and switching to `admitted` in one CAS transaction.

Requested image text is not an observed digest. If the installed gateway cannot expose a trusted resolved digest, the receipt must name only the evidence actually observed and the PR must narrow its image claim. Persistent storage resource identity is a separate future unit because the current Docker driver defaults `persist_workspace` off and the current image uses `/workspace` rather than `/sandbox`.

## Shared API

```text
POST /v1/works/{work}/execution-intents
GET  /v1/works/{work}/execution-intents/current
POST /v1/works/{work}/execution-intents/{intent}/admission
GET  /v1/works/{work}/execution-intents/{intent}/admission
```

Intent POST has no external effect. Admission POST starts or resumes reconciliation and returns `200 admitted`, `202 pending/reconciling`, `409 needs_attention`, `412 authorization_not_live`, or `503 gateway_unavailable`. GET is side-effect free. Stable DTO and bounded reason codes are shared by desktop, TUI and CLI. MCP may read status but cannot expose a model-callable Start authority.

## Admission guard and scope

This unit exposes only a guarded harmless health operation after binding. Before that operation it rechecks exact approved bytes, publication, window/blackout, policy, intent, binding, live workspace/sandbox IDs, labels, runtime generation and effective policy. Quantum graph dispatch and browser, terminal, Ghidra and BloodHound caller migration remain a later all-callers wave. That wave adds structured target checks where targets are observable and keeps terminal network enforcement at the verified OpenShell policy boundary.

Retirement and replacement are absent. Any identity mismatch closes admission and preserves evidence for operator review. A later generation cannot start until a separate retirement design proves the old owned resources disappeared.

## Verifiable units

1. RED then GREEN v5-to-v6 migration, immutable records and exact intent replay/conflict behavior with no OpenShell effect.
2. RED then GREEN authenticated local HTTP contract and side-effect-free GET.
3. Probe pinned v0.1.12 installed workspace/sandbox list, create, UUID replay, timeout/conflict and cleanup behavior. Wrap raw authenticated APIs only where the high-level SDK drops request IDs.
4. RED then GREEN pure complete-inventory classification, stable identity, attempt-token CAS and crash matrix with a scripted gateway.
5. RED then GREEN per-Work workspace and born-confined sandbox reconciliation plus immutable binding and harmless guarded health check.
6. Live two-Work test on the exact production image. Interrupt external boundaries, restart the Work service, prove one workspace and sandbox per Work, cross-Work isolation, policy/window/target denial, and cleanup by recorded IDs.
7. Linux full runtime tests and Clippy, native Windows Rust 1.100 WorkStore/service and packaged host tests, production image build, independent exact-head review and ready PR.

## Accepted limitations

- This unit does not prove persistent workspace storage or migrate the image to `/sandbox`.
- This unit does not dispatch a Quantum execution run or expose raw clients to product adapters.
- This unit supports one immutable sandbox lifetime per approved Work. Reapproval, retirement and generations are later explicit designs.
- Live gateway authorization, request replay and observed image evidence must be measured before the implementation is merge-ready.

## Measured workspace name correction

`openshell workspace create --help` on pinned OpenShell 0.1.12 limits workspace names to DNS-1123 syntax and 19 characters. The earlier `dcptw-<canonical Work UUID>` design exceeds that limit. A later reconciliation unit must derive the workspace name as `dw-<digest>`, where `<digest>` is 16 lowercase RFC4648 base32 characters without padding from the first 80 bits of SHA-256 over the canonical Work UUID bytes. The full Work UUID and owner nonce remain in resource labels. A matching short name with different full labels fails closed. This schema and intent unit does not create or persist an OpenShell workspace name.

The pinned 0.1.12 raw API replay probe used a stable create request UUID and returned the same workspace ID, `d62d9610-64fd-4058-8acf-dce49d7b2c52`. Reusing that UUID with different labels returned `FailedPrecondition`. Delete replay returned the same response. The final inventory contained only the default workspace and no sandboxes. The probe is stored at `/home/catow/.local/state/decepticon-execution-admission-openshell-20261221/request-replay-probe`. This evidence informs the later gateway unit and does not add an OpenShell effect to this unit.
