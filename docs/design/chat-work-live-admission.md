# Live admission for a claimed desktop run

## Goal

A claimed desktop run may use its one work-owned OpenShell sandbox only while the exact operator approval, execution window, run generation and live sandbox identity still agree. Every target-facing operation needs a new observation. The caller cannot supply a workspace path, sandbox name, approval hash or policy digest.

## Existing path and alternatives

`WorkStore::claimed_run_at` checks a claimed run against the protected approved receipt and time window. `WorkSandboxResolver::ensure_approved` may create one sandbox and verifies it at the end, but does not expose a noncreating observation for later operations. `OpenShellTransport` already asks an `AdmissionReader` before every daemon request. `LocalAdmissionSource` is tied to the legacy path-derived sandbox name and cannot express the stable work-owned identity.

1. Add an optional `WorkId` and run generation to `LocalAdmissionSource`. This spreads two identity schemes through its path-based checks and renewal code.
2. Add `WorkSandboxResolver::observe_existing` and a small `WorkAdmissionSource` that binds a `ClaimedWorkRun`, one `WorkSandboxIdentity` and one `VerifiedRuntime`. Reuse `OpenShellTransport`'s reader contract only after the work proof is complete.

Choose shape 2. The protected store owns run/approval state; the resolver owns gateway inspection; the source compares their observed identity. No generic workspace-string API is used for desktop works.

## Data shape and checks

`WorkLiveProof { claim, identity, runtime }` is an observation, not a transferable capability. `observe_existing(store, work_id)` lists the complete dedicated workspace inventory with no label filter, accepts exactly one sandbox, checks pinned image, compiled current policy, policy ACK, Ready phase, owner labels, gateway identity and runtime generation. It checks `sandbox_identity_at` before and after asynchronous gateway reads. It never creates, replaces or repairs a workspace or sandbox.

`WorkAdmissionSource` holds the original work ID, intent ID, run generation, owner nonce, sandbox ID and runtime generation. Its current reader calls `claimed_run_at(now)` and `observe_existing` at a fresh clock, comparing all original fields. It rejects a claim moved to `NeedsAttention`, an expired or blackout window, a changed RoE/policy, changed chat turn, foreign or duplicate sandbox, changed image or runtime restart. Recheck the clock after the final asynchronous read. The result's expiry is the earlier of the authorized window end and a short TTL. Renewal repeats the same proof and never accepts a changed sandbox ID or runtime generation.

`OpenShellTransport` may be created from this source only after the managed daemon passes work-owned readiness. The transport's existing per-request reader then calls the live proof; an SDK error after a mutating request has an unknown outcome and is never replayed automatically. The work host marks that run `NeedsAttention` through a separate terminal/recovery boundary. No transport or target-facing tool is exposed by this source unit alone.

## Verification gate

Use pure identity tests and a fake OpenShell gateway for one/zero/foreign/duplicate sandbox, owner and image change, policy ACK mismatch, restart, timeout and expiry during an asynchronous observation. Then run focused Rust tests through the shared build slot and a real gateway request from the native package. Until the matching runtime gate passes, do not connect this source to the desktop Start action or claim execution safety.

## Accepted deviations

None. Record reviewed deviations here.
