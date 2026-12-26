# Desktop work instruments

Status: proposed. This document fixes the execution and screen boundary for optional Browser, Ghidra, and BloodHound in the local Decepticon app. It does not enable any instrument by itself.

Review on 2026-12-16: the independent design review's three corrections were accepted by the document owner and incorporated below: future-run selection, RoE-bound control, and provider instance identity.

## Source observations

- Decepticon SaaS `main` at `36726ffcc` declares engagement run surfaces in `apps/web/src/app/[slug]/plugins/plugin-manifest.ts`, derives availability from actual runtime state in `run/console/instrument-policy.ts`, and opens the selected surface in `run-console-panel.tsx`. Its `modules/remote-desktop/desktop-session-request.ts` checks access, runtime and view/control mode; the display identity includes engagement, app instance and runtime generation. SaaS provisions separate E2B instrument companions. The local product cannot use that topology because one engagement owns exactly one OpenShell sandbox.
- The desktop visual baseline keeps chat primary and shows setup in the conversation when needed. Its Browser settings distinguish installed, selected and tool grants; its Tauri selection uses revisions. Host browser execution in that reference is not an authority model for Decepticon.
- Current OSS desktop (the stacked work branch after #1443) has a global `none`/`obscura` browser choice in `clients/desktop/src/connection-settings.tsx`. `WorkGraphConfig.browser_provider` conditionally registers Obscura tools through the work's admitted daemon. There is no work instrument selection/status contract, display protocol, Ghidra work adapter or BloodHound work adapter in the Rust Quantum graph. Python Ghidra and BloodHound skill/tool code is legacy capability, not proof that the native work graph can use or display those services.

## Required behavior

The conversation creates a work and interviews scope. When an instrument is relevant, chat can offer a short setup card; the user can also open the same work's Instruments panel. The card describes the requested capability and its current availability. Selection is an explicit operator action with a saved revision. Viewing an instrument cannot install, start, or grant model control of it.

Each work has one isolated OpenShell sandbox. Enabled processes, their files, browser profiles, visual display and tool endpoints live **inside that sandbox**. The trusted host owns selection, exact work/run binding and admission; the model can invoke only tools granted for that claimed run. A new work cannot see another work's instrument, even when both use the same provider or image.

The UI distinguishes `not_installed`, `off`, `selected`, `starting`, `ready`, `degraded`, and `ended`. `ready` requires a live, checked runtime generation. A plugin manifest or saved preference alone never produces `ready`. After a run ends, the screen may show saved frames/results, labeled with capture time; it must not call them live.

## Two shapes considered

### A. Work-owned instrument service (chosen)

```text
WorkInstrumentSelection { work_id, revision, enabled: Set<InstrumentId> }
ClaimedInstrumentSnapshot { work_id, intent_id, generation, selection_revision,
                            sandbox_binding_digest, enabled: Set<InstrumentId> }
InstrumentObservation { work_id, generation, sandbox_binding_digest, instrument,
                        app_instance_id, state, captured_at, frame_sha256? }
InstrumentControlGrant { work_id, generation, instrument, app_instance_id,
                         operator, expires_at, allowed_actions }
```

`WorkStore` saves the desired selection and pins a separate immutable snapshot when a run is claimed. An edit during a run changes only the desired selection for a later run; the current graph, processes and grants keep their pinned snapshot. The next Start shows the difference for explicit review. `WorkRunOwner` resolves one `WorkBinding`, then asks an instrument driver inside that binding to check/start only selected services. The driver reports observed state with the exact sandbox and generation identity. The same claimed snapshot determines which Quantum tools are registered. `WorkInstrumentService` exposes typed status, observation and separately granted input control to the desktop, CLI, TUI and MCP adapters. A pure read never calls the start path.

Browser first uses the existing work-bound Obscura runner. Today its result exposes an artifact path and hash, not an app instance ID. The provider must mint an instance nonce on each actual start/restart and expose it through a work-bound health observation; the trusted host maps that nonce and the admitted sandbox identity to `app_instance_id`. A successful sandbox screenshot can become a bounded, hashed frame record only after the host verifies the artifact bytes, reported hash and current instance nonce. The desktop reads the latest saved frame without navigating the host webview to a target. A future live frame channel must carry the same identity and have bounded size/rate. Ghidra and BloodHound need their service processes and tool adapters inside the pinned work image before the driver can report `ready`.

### B. Desktop-owned native apps and sidecars (rejected)

The Tauri host would launch a browser, Ghidra and BloodHound outside OpenShell, mount work files into them, and connect their local ports to the agent. This gives every tool a second filesystem and network authority. It makes one work's isolation depend on host profile cleanup and several process managers. It also makes CLI/TUI/MCP parity depend on the desktop being open. This does not meet the one-sandbox work boundary.

## State and API boundaries

1. `instrument_catalog(work_id)` returns installed capability from a **new trusted host manifest** keyed to the pinned sandbox image digest, plus the current desired selection. OSS does not yet have this manifest. A file supplied by the sandbox cannot assert its own capability or trust. Catalog lookup does not contact target hosts or start a process. UI can show unavailable dependencies and an install/image choice; it must not claim they are ready.
2. `set_work_instruments(work_id, expected_revision, enabled)` is an idempotent, operator-owned update to desired selection. Reject stale revisions. If a run is already claimed, leave its snapshot unchanged and label the new selection `next run`; never change its graph or services in place. The next Start compares desired selection with the last pinned snapshot for explicit review. The global model/OpenShell connection form stays a device setup surface, not the work's tool grant.
3. `start_work_run` pins selection with RoE, image digest, sandbox identity and run generation. The driver starts or attaches only inside the admitted sandbox. Failure yields a named `degraded` or `needs_attention` state; it never silently drops a selected tool.
4. `observe_work_instrument(work_id, generation, instrument, after_frame)` reads saved or currently admitted observations. It never provisions. Reject mismatched work, generation, sandbox binding or app instance. Bound frame bytes, dimensions and poll rate; store provenance and SHA-256. Give old frames an explicit retained/expired state.
5. `request_instrument_control(...)` is a separate, visible operator action. Control grants bind the approved RoE and policy hash, target set, run generation, app instance, operator, short expiry and action scope. Every control action must pass the same target and prohibited-action policy enforced for agent tools and be auditable. Raw RFB keyboard/clipboard control is unavailable until that enforcement exists; an expiring token alone cannot keep a browser inside scope. A frame viewer starts view-only. Do not relay desktop input through a passive observation API.

The daemon/bridge inside OpenShell must authenticate its instrument calls through the same admitted session as other work tools. The Tauri frontend talks to the trusted local Rust service through typed commands. No target URL, BloodHound port, Ghidra socket, credential or raw sandbox control token is exposed to web content. Text and image results are treated as untrusted display data.

## Instrument-specific acceptance

| Instrument | Availability before `ready` | Agent tools | Screen |
| --- | --- | --- | --- |
| Browser | Obscura binary and private profile in the pinned work image; healthy instance nonce in this sandbox | Existing `work_browser_tools`, gated by claimed selection and RoE | Bounded screenshot observation first; view-only until policy-enforced input actions exist |
| Ghidra | Pinned Ghidra/JDK and display service in the same image; healthy per-work project | Rust work adapter for bounded import, analysis, decompile and xrefs; no host file path | Generation-bound work display; saved analysis remains available after run |
| BloodHound | Pinned local CE dependencies and storage in the same sandbox, with per-work data and no shared tenant | Work-bound ingest/query adapters, no passwords or hashes in tool arguments, bounded read queries | Generation-bound graph display; distinguish upload/ingest completion from merely opening the viewer |

Ghidra and BloodHound are `not_installed` until their image and service checks exist. Their UI entries may explain the capability, but cannot display a fake working desktop. The user's choice to enable one never creates a second OpenShell sandbox.

## Implementation and verification order

1. Add the work-scoped selection and observed status contract; route the existing Obscura tool grant through the pinned run snapshot. Show the chat setup card and work Instruments panel from the same status source. Test stale revisions, work isolation, absent binary and run pinning.
2. Save work-bound browser frames after actual browser screenshots and show them in a view-only panel. Verify frame bytes, identity, retention, absence of host navigation and the desktop rendered flow. Add input control only with a distinct grant and live transport.
3. Package and qualify Ghidra in the same pinned sandbox image, add its Rust adapter, then wire its actual state and viewer.
4. Package and qualify BloodHound CE and its data services in the same pinned sandbox, add work-bound ingest/query adapters, then wire its actual state and viewer.
5. Use the same Rust service types for CLI/TUI/MCP, and run local end-to-end checks for work isolation, RoE, restart/recovery, tool failure and Windows Tauri packaging. Record actual image identity, display generation and measurements. A browser mock or typecheck is insufficient for native instrument readiness.
