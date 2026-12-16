# One OpenShell sandbox per desktop work

## User contract

Each desktop work owns one isolated OpenShell workspace and at most one sandbox in it. A later RoE edit never silently creates a second sandbox. Chat and scope review remain available when execution is refused.

## Existing boundaries

`WorkStore::admission_snapshot` binds a work ID to the exact published RoE, policy hash, completed chat turn, and canonical local workspace. `admission_window_at` checks the approved time window at an injected instant. Both are transient observations; neither grants a run. The current `LocalBindingResolver` accepts a workspace path and derives the sandbox name from the approval and policy hashes. It may create another sandbox after a hash change, so it cannot serve the work-owned path.

## Shapes considered

1. Extend `LocalBindingResolver` with an optional `WorkId` and change its naming and verification rules when set. This leaves one mutable resolver with two identity regimes and many conditional branches in provisioning, daemon startup, and admission readers.
2. Give desktop works a separate `WorkSandboxResolver` with `WorkId` as its sole public identity. Reuse lower-level OpenShell policy, daemon and transport primitives only after their names and proof inputs are explicit. Keep the legacy resolver for CLI/TUI during migration.

Choose shape 2. Work identity has one owner, and every desktop caller must provide a `WorkId`. The work path comes only from the protected store. This avoids treating a tool-supplied workspace path as authorization.

## Proposed data shape

`WorkSandboxIdentity { work_id, local_workspace, openshell_workspace, sandbox_name, owner_nonce }` comes from the protected `WorkStore` row after an admission snapshot. The OpenShell workspace and sandbox names are deterministic from the canonical UUID in `WorkId`, not from RoE hashes or editable labels. The owner nonce is generated with the work and stored outside the sandbox. OpenShell workspace labels bind the work ID and owner nonce; sandbox labels bind those plus the approved document and policy digests. A configured image must be pinned by digest before creation. The resolver compares the exact image and live runtime policy on reuse.

`WorkExecutionObservation { snapshot, valid_until, sandbox_id, runtime_generation }` is a short-lived observation, not a transferable capability. A future explicit run grant will bind this observation to a user action. The operation reader repeats WorkStore approval and time-window checks with a fresh clock, then checks the live OpenShell gateway and sandbox before every target-facing operation. It rejects an expired `valid_until` even if an earlier check succeeded.

## State sequence

1. Read `admission_window_at(work_id, now)` and a protected owner nonce. Fail before OpenShell creation when the snapshot or clock is invalid.
2. Look up the dedicated OpenShell workspace. If missing, create it with owner labels, then read it again. Verify exact name, owner labels and active phase. A timed-out create has unknown outcome; read again before deciding what exists.
3. List **all pages** of sandboxes in that workspace with no label filter. Zero means one create may be attempted under the stable name with compiled policy from birth. One means verify its exact name, owner/binding labels, pinned image, phase, policy and runtime. More than one, or any mismatch, fails closed. A create timeout is followed by inventory observation, never a different-name retry.
4. Repeat the WorkStore snapshot and fresh time check after each asynchronous creation and after daemon readiness. If anything changed, stop before exposing a transport.
5. Before each operation, repeat the protected snapshot, window and live-runtime checks. Changes in chat, RoE, owner, gateway, image, sandbox inventory or policy revoke the reader. No automatic sandbox replacement or in-place policy change occurs.

The dedicated OpenShell workspace is an isolation boundary and a complete inventory scope. A sandbox with an unexpected label still counts. A failed or orphaned sandbox needs an explicit operator recovery flow; it is never hidden by filtering inventory.

## Verification gate

Use pure naming and inventory tests plus a fake OpenShell gateway for zero, one, duplicate, foreign, timeout and restart cases. Test changed chat/RoE, time-window end and blackout, and a denied attempt to replace `plan/roe.json`. Then run the affected Rust tests and one native desktop work through a real OpenShell gateway. Until these pass, this design does not authorize a run or prove sandbox isolation.

## Accepted implementation deviations

The first implementation unit exposes a read-only, unfiltered inventory inspection and a protected identity observation. It does not create an OpenShell workspace or sandbox. Creation waits for the explicit run-grant boundary so an ordinary scope review cannot allocate execution resources. The intended state sequence above remains the target.
