# Work-owned OpenShell sandbox

This design defines the execution boundary for a chat-created work. It does not describe the legacy Go direct-machine launch. The Rust `WorkStore` owns the work record and the OpenShell binding. The gateway owns the running workspace and sandbox.

## Invariants

- A work has no OpenShell sandbox before its exact RoE receives an operator approval receipt.
- One approved work has at most one admitted sandbox ID. Two work IDs never share a sandbox, workspace, work-data mount, credential, or target policy. Trusted read-only runtime image mounts are outside this work-data rule.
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

Derive both OpenShell names from the canonical work ID and owner nonce. Hash the canonical work ID bytes, a NUL separator, and the owner nonce bytes with SHA-256, take the first 80 bits, and encode them as 16 lowercase RFC 4648 base32 characters without padding. The workspace name is `dw-` plus that suffix. The sandbox name is `ds-` plus the same suffix. Both names are 19 characters. Bind the full work ID and owner nonce in gateway labels. Names based on the local workspace path or policy hash can leave an old sandbox alive when either value changes. A matching short name with different labels is a foreign resource.

## Storage and mount contract

An OpenShell workspace is an API isolation scope, not a filesystem mount record. At the pinned OpenShell revision, `GetWorkspace` returns metadata and status. `GetSandbox` returns the requested sandbox spec and status, not the mounts applied by the compute driver. Neither response proves that two works have disjoint storage.

The current [sandbox image](../../containers/sandbox.Dockerfile) sets `WORKDIR /workspace`. The pinned [Podman driver](https://github.com/NVIDIA/OpenShell/blob/2b9b535669d7348d109ca3193a8114eb30d53435/crates/openshell-driver-podman/README.md#oci-working-directory) creates its managed workspace volume when the image working directory is unset, `/`, or `/sandbox`. With `/workspace`, the working directory stays in the container filesystem. The current image therefore does not qualify for a managed-volume work sandbox. Its entrypoint also sets `HOME=/workspace` for a non-root process.

Use a dedicated work sandbox image with `WORKDIR /sandbox` and `ENV HOME=/sandbox`. The pinned Podman driver overrides the image entrypoint with its supervisor, so the image cannot rely on `sandbox-entrypoint.sh` to set `HOME`. Keep the existing image for its current Compose path. The work sandbox request must use a pinned image digest and must not request caller mounts through `template.driver_config`. The compute driver must create a distinct managed volume for each sandbox ID. The Podman driver [derives that volume name from the sandbox ID](https://github.com/NVIDIA/OpenShell/blob/2b9b535669d7348d109ca3193a8114eb30d53435/crates/openshell-driver-podman/src/container.rs#L186-L190), but a derived name alone is not proof of the mounted volume.

The image change requires a separate work-owned file path contract. The current Rust [sandbox client](../../runtime/quantum-agent/src/sandbox/client.rs), Python [daemon client](../../packages/decepticon/decepticon/backends/daemon_client.py), sandbox [kernel](../../packages/decepticon/decepticon_sandbox/kernel/core.py), and [managed startup](../../packages/decepticon/decepticon_sandbox/server/managed_start.py) use `/workspace`. Move the new work-owned runtime and its browser and artifact tools to `/sandbox` together. Preserve `/workspace` for existing Compose sessions. Do not treat an image `WORKDIR` change as a file path migration. Keep the protected `WorkStore` and committed artifact snapshots outside the sandbox. Transfer versioned inputs and outputs through the admitted sandbox API so replacement of a sandbox cannot silently replace the authoritative work record.

A caller mount at `/workspace` would keep the current image path, but its host source or external volume could be shared across works. It requires separate mount ownership and driver configuration checks. The managed-volume profile avoids that extra input in the first work-owned implementation.

Admission needs a trusted observation of the selected driver's effective workspace mount and its sandbox owner. The first supported driver can provide this through a verified gateway capability or a host-owned driver inspection with a stable resource ID. Check that the observed volume belongs to exactly one sandbox ID and that no other work uses it. If the gateway or host cannot supply that proof, retain the execution intent and block target-facing calls. A requested `driver_config` value or a successful sandbox create response cannot substitute for the observation.

## Admission sequence

1. The operator approves the exact RoE. `WorkStore` publishes `plan/roe.json` and records the receipt. This step creates no sandbox.
2. The trusted host records an execution intent in one transaction. It requires an `approved` work, an approved publication receipt, the current RoE bytes and policy digest, an active authorized time window, and no competing unresolved intent. The renderer and the model cannot create this record directly.
3. A per-work owner reconciles the gateway's complete authenticated inventory. It verifies all pages before treating absence as proven. It rejects an unknown, foreign, duplicate, or mismatched workspace or sandbox. An inventory error cannot authorize creation.
4. If the work-owned workspace is absent, create it with the fixed name and owner labels. Verify its live name and labels before sandbox creation. A same-name foreign workspace blocks admission. A workspace create timeout has an unknown outcome; reconcile the complete inventory before retrying. A workspace has no mount to verify at this step.
5. If no owned sandbox exists, send one sandbox create request into that verified workspace with the fixed sandbox name, owner labels, selected image, and compiled RoE policy. Policy must be present at creation. A timeout or disconnected response has an unknown outcome. Reconcile inventory before retrying; never assume that the first create failed.
6. Check the returned sandbox ID and the live labels, workspace, image, policy, readiness, and observed work-data mount. If the driver cannot prove the effective mount and its owner, block admission. Store the ID and generation durably before admitting a run. A process restart repeats inventory reconciliation against this record.
7. Immediately before each target-facing dispatch, check the receipt, current time, exact RoE and effective policy, stored binding, and live gateway observation again. A mismatch closes admission.

Creation and adoption use one serialized owner per work. A process-local mutex alone is insufficient if two host processes can control the same gateway. That deployment needs a shared lease or a single-writer service before it is supported.

## Retirement and recovery

Stop admission before policy rotation, RoE revocation, image replacement, or work closure. List all gateway resources with the expected work ID and owner nonce. Request deletion for every provably owned generation, then observe disappearance in a complete fresh inventory. Preserve foreign resources. Keep an ambiguous or unowned legacy sandbox for operator review and deny the new run. If deletion or observation fails, retain a `needs_attention` binding and do not create a replacement.

A crash can occur after the create RPC and before the binding commit. On restart, reconcile the complete inventory by fixed name and owner nonce. Adopt only one sandbox whose live identity and policy match the intent. If the gateway cannot prove the applied policy or a unique ID, fail closed. A crash after the binding commit uses the same check before execution. The gateway's actual behavior under timeout, pagination, deletion, and policy observation must be measured before this protocol is merge-ready.

The Go launcher keeps its legacy direct-machine RoE and `.started` behavior. It must not silently attach that namespace to a chat-created work. A future Go bridge must accept an approved work ID and use the Rust admission service; moving `MarkStarted` alone would reopen edits to legacy RoE.

## Verification required before execution ships

Use an isolated real OpenShell gateway and two disposable, approved works with disjoint scopes. Record the gateway version, image digest, work IDs, sandbox IDs, labels, policy hashes, and commands in a verification receipt.

1. Confirm inventory contains zero work sandboxes before approval and after approval without execution intent.
2. Start both works with the dedicated `/sandbox` image and work-owned file clients. Confirm exactly one distinct sandbox and workspace per work. Record each observed workspace volume resource ID and prove that the two work-data mounts and credentials are disjoint. Write, read, and reopen an artifact through the Rust client and sandbox daemon. Attempt cross-work path and target access and record denial with no side effects. Restart one sandbox and confirm that its committed artifacts still come from `WorkStore`.
3. Race two admission requests for one work. Confirm one sandbox ID and one durable binding after restart.
4. Interrupt creation before its response and after gateway creation. Confirm inventory reconciliation adopts one matching sandbox or blocks. It must not create a second one.
5. Change or revoke RoE while a job runs. Confirm admission stops, the old sandbox disappears before any replacement appears, and an unknown or foreign same-name resource blocks the run.
6. Recheck every target-facing adapter, including browser, Ghidra, and BloodHound, against the admitted sandbox. A helper process outside this policy must not become a second unconfined work sandbox.

Current `sandbox::provision::ensure_policy_sandbox` uses path and policy hashes for its name. That legacy identity is separate from the work-owned `dw-` and `ds-` names. The current Work execution contract below records the implemented intent, binding, daemon, and Quantum run path.

## Current Work execution contract

`WorkStore` schema version 10 stores one immutable execution intent per work, one mutable sandbox reconciliation, and one immutable sandbox binding. Reconciliation states are `pending`, `reconciling`, `admitted`, and `needs_attention`. Inserting the binding receipt is the only transition to `admitted`. An exact intent replay returns the stored intent after the authorization window ends and after the product image configuration changes. A new intent requires an approved work, the latest candidate and operator action, matching RoE and policy digests, a live window, and no competing intent. Product configuration supplies the pinned sandbox image.

The authenticated [local work service](chat-work-local-service.md) records the intent, runs admission, attaches the bound daemon, and invokes the pinned Quantum graph. Admission POST rejects a nonempty body. Admission GET reads stored state. A timeout or disconnect leaves the same attempt `reconciling`. Retry uses the same request UUID and inventories before any create.

Binding admission and daemon attachment are separate steps. Runtime POST rechecks host authorization and live gateway identity, starts or reuses the daemon in the bound `ds-` sandbox, and keeps the transport in one process-local registry. Concurrent POSTs share one initialization. Runtime GET reports `attached`. Daemon startup stays on POST.

One exact admitted binding owns one logical Quantum run. The run stores a server-owned graph ID and graph revision SHA-256. The server owns the graph pin, binding digest, runtime generation, and checkpoint thread ID. At most one attempt is active. Retry is legal only when dispatch never committed. Resume is legal only from `paused` and must name the selected checkpoint namespace and ID. `outcome_unknown` forbids automatic retry or resume.

The official `quantum-agent-checkpoint-sqlite` saver writes checkpoint bytes into the protected `WorkStore` database. A later transaction writes the immutable saver manifest and the checkpoint receipt together. A crash can leave an unauthoritative orphan. A receipt requires a complete manifest. On Windows, existing `-wal`, `-shm`, and `-journal` files receive the same protected private DACL as the main index before the saver opens them.

The run event ledger is finite. Sequences 1 through 4094 hold ordinary events. Sequences 4095 and 4096 are reserved for budget exhaustion, cancellation, and the final terminal result.
