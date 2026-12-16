# Work-owned execution binding

## Goal

After a separate operator Start action, the native desktop runs the Decepticon Quantum coordinator against exactly the approved engagement in its single OpenShell sandbox. Every target-facing operation repeats the protected work, run, time, and live sandbox checks. A restart with an uncertain outcome pauses for operator review instead of replaying a command.

## Current systems

`WorkStore` owns the approved RoE, latest completed intake turn, canonical local workspace and inert `WorkRunIntent`. `WorkSandboxResolver` owns a deterministic per-work OpenShell workspace and one sandbox, but currently has no caller. The existing CLI/TUI execution backend takes a workspace path from a run and uses `LocalBindingResolver`; its sandbox name changes with RoE/policy hashes. `OpenShellTransport` already calls an admission reader before each daemon request. `work_server` owns the native desktop's private stdio connection and tool-free intake graph. The Quantum API server builds the 16-role execution graph in its own binary. Its factory and the desktop work host are not shared. The retained session daemon is Python inside the current sandbox image.

## Shapes considered

1. Pass the desktop work's path into the existing `LocalBindingResolver` and reuse the Quantum API server. This permits a second sandbox after policy change and trusts a path-shaped run field to select a work. It also crosses the private native host boundary through a separately served API.
2. Give `work_server` a work-owned execution binding. The trusted host claims a durable intent, resolves `WorkId` through `WorkStore`, verifies the one sandbox, and provides a work-specific backend to a shared graph factory. The admission reader repeats this proof on every sandbox call. Native requests never provide a workspace path or sandbox name.

Choose shape 2. The same protected work identity drives approval, sandbox resolution, graph state, findings and later chat turns. Keep the legacy CLI/TUI resolver until their callers migrate to a work identity; do not silently route desktop calls through it.

## Core data and ownership

`WorkRunIntent` is the operator's durable request. A single atomic `claim_run_intent(work_id, intent_id, now)` moves `Pending → Claimed` only after `run_intent_at` rechecks the exact receipt, latest chat turn, safe paths and current window. It returns a typed `ClaimedWorkRun` with work ID, intent ID, bound hashes and a new host run generation. Only the trusted work host can call it. A repeat claim fails; no startup path auto-replays a claimed run. On service startup, an interrupted `Claimed` run becomes `NeedsAttention` and still blocks a second intent. `Ended` is the only terminal state. An explicit recovery flow will later decide how to inspect or end an uncertain run.

`WorkExecutionBinding` is process-local and nonserializable. It is constructed only from a currently claimed run, `WorkSandboxResolver::ensure_approved`, and a matching `VerifiedRuntime`. Its `AdmissionReader` checks fresh `WorkStore` claim/approval/window state, complete unfiltered OpenShell inventory, pinned image and live policy/runtime identity immediately before each operation. The reader compares sandbox ID and runtime generation with the original binding. Expiry is the earlier of the authorized window end and a short observation TTL; a renewal repeats the entire proof. A failed or unknown check closes the transport. No graph state, tool argument or Tauri payload supplies the work path, sandbox name or admission receipt.

The work host starts the retained daemon by explicit work-owned sandbox name only after claim and live verification. A failed startup or command of uncertain outcome marks the run `NeedsAttention`; no automatic retry creates another sandbox or repeats a mutating command. The Python daemon remains a documented compatibility dependency until its Rust replacement is verified. The public-web browser, Hydra and BloodHound paths require separate tool permission decisions and cannot inherit the work sandbox capability merely because a work exists.

`DesktopExecutionGraphFactory` shares coordinator and specialist graph assembly with the current Quantum API binary. It takes a work-specific backend and tool manifest, not a workspace string. The work host owns a durable work/run thread and event stream. `Graph::invoke` uses a null saver, so desktop execution must use Quantum's `pregel::invoke_v2` with a private SQLite saver rather than the intake graph's stateless call. The saver belongs to the protected work state, never the mounted sandbox workspace. Findings and progress are persisted against the same `WorkId` and exposed through bounded native reads. The desktop UI shows Start only after current approval and window checks, then shows run state, streamed chat, findings and artifacts. The browser-only preview cannot start a run.

## Delivery sequence

1. Protected claim lifecycle and restart interruption, with deterministic state tests. No sandbox or agent caller in this unit.
2. Construct a work-owned live admission reader and transport from a claimed run; test fake gateway changes in owner, inventory, image, policy, runtime generation and time. Refactor the daemon startup function to accept a verified explicit sandbox identity. No UI exposure yet.
3. Share graph construction, persist run events/findings, and connect the native Start command to the claim and binding. Verify a real OpenShell work with the native Tauri package before enabling target-facing controls. Provide explicit recovery and pause/resume flows.
4. Migrate CLI/TUI/MCP/skills callers to the same work model as their existing behavior permits, then replace the retained Python daemon with Rust and verify parity. Record each compatibility boundary.

This sequence is not permission to ship a partial execution path. Until the native live gate in step 3 passes, the existing desktop screen must not display a Start control that implies tools can run.

## Verification

Run focused WorkStore state tests, fake gateway admission/transport tests, Quantum graph event persistence tests, native Windows package/restart checks and one real OpenShell engagement. Include expiry during an in-flight check and after it, a changed RoE, changed latest turn, foreign/duplicate sandbox, changed gateway identity, daemon timeout and repeated Start request. All full Rust and package builds use the shared build slot. A source review or browser demo alone cannot establish runtime safety.

## Accepted deviations

None. Record reviewed deviations here with their rationale and reviewer.
