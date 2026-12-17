# Work-owned OpenShell sandbox

This design defines the execution boundary for a chat-created work. It does not describe the legacy Go direct-machine launch. The Rust `WorkStore` owns the work record and the OpenShell binding. The gateway owns the running workspace and sandbox.

## Invariants

- A work has no OpenShell sandbox before its exact RoE receives an operator approval receipt.
- One approved work has at most one admitted sandbox ID. Two work IDs never share a sandbox, workspace, mount, credential, or target policy.
- Approval alone does not create a sandbox. A separate execution intent starts admission.
- Every target-facing call checks the current approval receipt, time window, sandbox ID, owner label, image, and effective policy. Missing or ambiguous evidence denies the call.
- A second generation cannot start until the gateway confirms that the previous owned sandbox has disappeared. A failed check leaves the work blocked and retains the binding for reconciliation.

## Durable records

Keep the records in protected `WorkStore` state outside sandbox mounts. Extend the current work and RoE schema when implementing this design.

| Record | Required fields | Owner |
| --- | --- | --- |
| Work | `work_id`, random `owner_nonce`, state | `WorkStore` |
| Approval | exact RoE bytes and SHA-256, compiled policy SHA-256, candidate and transcript revision, operator action ID | `WorkStore` |
| Execution intent | work ID, approval `candidate_id`, `operator_action_id`, exact RoE and policy digests, requested generation, request ID, state | `WorkStore` |
| Sandbox binding | work ID, owner nonce, fixed workspace and sandbox names, gateway sandbox ID, image digest, policy digest, generation, observed state | `WorkStore` |

Derive the OpenShell names from the immutable work ID, for example `dcptw-{work_id}` and `dcpt-{work_id}`. Bind both names to the stored owner nonce with gateway labels. Names based on the local workspace path or policy hash can leave an old sandbox alive when either value changes. A matching name without the expected nonce is a foreign resource, not an adoptable sandbox.

## Admission sequence

1. The operator approves the exact RoE. `WorkStore` publishes `plan/roe.json` and records the receipt. This step creates no sandbox.
2. The trusted host records an execution intent in one transaction. It requires an `approved` work, an approved publication receipt, the current RoE bytes and policy digest, an active authorized time window, and no competing unresolved intent. The renderer and the model cannot create this record directly.
3. A per-work owner reconciles the gateway's complete authenticated inventory. It verifies all pages before treating absence as proven. It rejects an unknown, foreign, duplicate, or mismatched workspace or sandbox. An inventory error cannot authorize creation.
4. If the work-owned workspace is absent, create it with the fixed name and owner labels. Verify its live name and labels before sandbox creation. Admission also requires a trustworthy observation of its effective mount. If the gateway cannot provide one, block admission until that capability exists. A same-name foreign workspace blocks admission. A workspace create timeout has an unknown outcome; reconcile the complete inventory before retrying.
5. If no owned sandbox exists, send one sandbox create request into that verified workspace with the fixed sandbox name, owner labels, selected image, and compiled RoE policy. Policy must be present at creation. A timeout or disconnected response has an unknown outcome. Reconcile inventory before retrying; never assume that the first create failed.
6. Check the returned sandbox ID and the live labels, workspace, image, policy, and readiness. Store the ID and generation durably before admitting a run. A process restart repeats inventory reconciliation against this record.
7. Immediately before each target-facing dispatch, check the receipt, current time, exact RoE and effective policy, stored binding, and live gateway observation again. A mismatch closes admission.

Creation and adoption use one serialized owner per work. A process-local mutex alone is insufficient if two host processes can control the same gateway. That deployment needs a shared lease or a single-writer service before it is supported.

## Retirement and recovery

Stop admission before policy rotation, RoE revocation, image replacement, or work closure. List all gateway resources with the expected work ID and owner nonce. Request deletion for every provably owned generation, then observe disappearance in a complete fresh inventory. Preserve foreign resources. Keep an ambiguous or unowned legacy sandbox for operator review and deny the new run. If deletion or observation fails, retain a `needs_attention` binding and do not create a replacement.

A crash can occur after the create RPC and before the binding commit. On restart, reconcile the complete inventory by fixed name and owner nonce. Adopt only one sandbox whose live identity and policy match the intent. If the gateway cannot prove the applied policy or a unique ID, fail closed. A crash after the binding commit uses the same check before execution. The gateway's actual behavior under timeout, pagination, deletion, and policy observation must be measured before this protocol is merge-ready.

The Go launcher keeps its legacy direct-machine RoE and `.started` behavior. It must not silently attach that namespace to a chat-created work. A future Go bridge must accept an approved work ID and use the Rust admission service; moving `MarkStarted` alone would reopen edits to legacy RoE.

## Execution intent foundation

The first implementation adds `execution_intents` to protected WorkStore schema v5, following the existing v4 RoE receipt. The authenticated loopback work service accepts a request ID plus the candidate ID, exact RoE SHA-256, and operator action ID displayed to the operator. A single SQLite `BEGIN IMMEDIATE` claim checks the approved work and published receipt, current completed intake turn, and authorized window before recording a pending intent. A matching request can replay its durable identity after the window closes to resolve a lost response; a different request conflicts. Replay does not renew authorization or dispatch execution. The record is inert: it makes no gateway call, creates no workspace or sandbox, and authorizes no target-facing execution. Admission must independently recheck the active window, protected RoE file, and live policy because the file cannot be atomically checked with the SQLite claim. This service uses the current loopback HTTP protocol; earlier bounded-stdio and schema-v7 sketches do not describe the current implementation.

## Verification required before execution ships

Use an isolated real OpenShell gateway and two disposable, approved works with disjoint scopes. Record the gateway version, image digest, work IDs, sandbox IDs, labels, policy hashes, and commands in a verification receipt.

1. Confirm inventory contains zero work sandboxes before approval and after approval without execution intent.
2. Start both works. Confirm exactly one distinct sandbox and workspace per work, with disjoint mounts and credentials. Attempt cross-work path and target access and record denial with no side effects.
3. Race two admission requests for one work. Confirm one sandbox ID and one durable binding after restart.
4. Interrupt creation before its response and after gateway creation. Confirm inventory reconciliation adopts one matching sandbox or blocks. It must not create a second one.
5. Change or revoke RoE while a job runs. Confirm admission stops, the old sandbox disappears before any replacement appears, and an unknown or foreign same-name resource blocks the run.
6. Recheck every target-facing adapter, including browser, Ghidra, and BloodHound, against the admitted sandbox. A helper process outside this policy must not become a second unconfined work sandbox.

Current `sandbox::provision::ensure_policy_sandbox` uses path and policy hashes for its name. Draft #1412 adds retirement for that legacy identity, but it does not establish work ID ownership. Draft #1527 supplies the approved RoE record; it does not yet supply execution intent or a sandbox binding. The older desktop execution branches contain naming and inventory experiments. Their admission state checks predate the current `approved` work state and require a fresh implementation.
