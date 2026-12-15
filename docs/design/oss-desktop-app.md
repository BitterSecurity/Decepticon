# Decepticon OSS desktop app

Status: in implementation, 2026-12-15. Baseline: OSS `37498c82`, SaaS desktop `36726ffc`, Manul `d42a31bd` plus the MANUL-053/054 integration branch. The product is a separate, publicly sourced Decepticon desktop app. Manul may later read its verified local status without owning its runs.

## User result and boundaries

The user can work with the same Decepticon engagements, conversations, runs, findings, evidence and progress available through the CLI/TUI, in a native desktop app. A Decepticon avatar and chat are the primary way to start and steer work. A persistent adjacent workbench shows the run phase, approval requests, agent activity and source-linked findings without making the user reconstruct them from chat. The UI offers session recovery, explicit authorization, optional Ghidra/BloodHound/browser capabilities and a local-only profile. It does not require SaaS sign-in, organization, billing or hosted storage. Rust owns the native host, session transport and privileged tools; React renders the desktop view. The Quantum runtime remains the provider of record. The current default Python runtime and the opt-in Rust server are distinguished until parity is verified.

## Reuse assessment

| Source | Reuse | Constraint |
| --- | --- | --- |
| Manul `src/desktop/saas-glass` | Liquid Glass component and tokens are MIT licensed by Fan Li; preserve its notice if copied. | The Manul app's other artwork and code have separate provenance and must not be assumed redistributable. |
| [open-bot-avatar](https://github.com/DominikScholz/open-bot-avatar) 0.5.2 | Use its glass material for the coordinator and all standard Quantum specialists, with one shape per role. | MIT license notice is bundled with the copied gallery definitions. Material rendering needs WebGL2 and falls back to the library's simpler renderer where unavailable. |
| Manul `glass-navigation.css` and desktop layout | Use the interaction and focus treatment as a design reference. | Implement Decepticon navigation for its own information hierarchy and keep readable fallbacks for reduced transparency. |
| SaaS `packages/product-ui` Run and Findings workspaces | Use the conversation/workbench and list/detail hierarchy. | The private package is not an OSS dependency. Port only code whose publication rights and dependencies are reviewed. |
| OSS `clients/cli` and `clients/shared/streaming` | Share the Quantum event and session semantics, including interrupted, paused and resumed runs. | A web rendering cannot claim completion from a stream disconnect. |
| OSS `runtime/quantum-agent` | Rust server, typed local session CLI and provider-owned checkpoints. | Current `quantum_local` metadata is unverified and read only. The Rust runtime has not passed full CLI/TUI parity. |
| [ARTEX global edition](https://github.com/artex-global/artex-global) (checked 2026-12-15) | Its documented dashboard, findings and human-in-the-loop chat show the value of keeping task progress and evidence visible beside chat. | Use the information hierarchy as research, not its AGPL code or visual assets. The user's selected ARTEX fork is unconfirmed. |

Chat is the lowest-friction entry for a request or follow-up, but a security operator also needs durable, inspectable state. A message can summarize a finding; the finding card must still show its scope, verification state and exact evidence revision. A message can say an agent is working; the workbench must still show the actual run ID, phase and pause/cancel state. The avatar reflects confirmed host state and never invents progress from a model reply. The roster currently contains 18 standard specialists; the UI reads the role IDs and descriptions from `role_roster.json`, so the earlier assumption of 16 is not embedded in the app. Idle avatar motion does not imply agent activity.

## Types and ownership

`DesktopInstallation` binds one selected executable, server process and local workspace. `EngagementSelection` binds one engagement and runtime namespace. `SessionView` is a typed projection of provider-owned thread/run state, and `FindingView` references a provider artifact revision and independent verification state. The desktop host stores grants and selection; Quantum stores checkpoints, messages, runs and artifacts. A session read cursor never grants start, resume, cancel, model disclosure or tool execution. The renderer receives projections and opaque IDs, not a path or auth secret.

The next read-only unit projects one scoped Quantum checkpoint into `Transcript { threadId, checkpointId, messages, pendingNodes, truncated }`. The Rust host fetches the thread record and the state separately, checks the exact engagement and workspace in the thread metadata and any checkpoint scope fields, then passes only human and AI text to React. The web development adapter follows the same contract. `pendingNodes` names nodes in the last saved checkpoint; it is not a live run indicator. A later owned-service transport must preserve this contract while adding run events, cancellation and provenance.

The app starts with a locally useful desktop shell and read-only session observation. Development uses a web preview against the real local Quantum API for fast desktop QA; the packaged app uses a Rust host transport. The preview is explicitly labeled unverified until the owned service contract passes. The app's Run, Findings and optional tools advance as separately verifiable units, but release acceptance covers the complete flow.

The host can start the separately proposed [owned server contract](https://github.com/BitterSecurity/Decepticon/blob/feat/quantum-local-service-proof/docs/design/quantum-owned-local-session.md) in PR #1368, pass a fresh startup secret, authenticate the API and verify a signed session page before displaying rows. A checkpoint read is bracketed by signed page reads and rechecks its exact scope. The current development path inherits model settings and uses the server's in-memory session store unless a persistent store is separately configured. A valid MAC and live child alone do not establish executable, port or workspace file ownership. The UI labels this state as authenticated with native ownership checks pending.

## Run transport decision

The desktop can either create and consume a run in one `/runs/stream` request, or create a run with `POST /threads/{id}/runs` and observe that run by its returned ID. The single stream gives token-level feedback, but the client must recover the ID from an early event and distinguish a transport close from a completed or interrupted run. The separate create request gives the native host an authoritative run ID before the UI starts observing. Use the separate create request first. The host owns the ticket and permits one outstanding run on its selected thread; React receives a bounded status projection. Poll the server's run record and checkpoint to recover from UI refresh. Add a resumable event stream for specialist activity after the create, cancel and reconnect states are verified. A disconnected observer does not complete or cancel the run.

The first chat path uses the planning assistant `soundwave` without execution tools. Starting or resuming an execution assistant must check the same role purpose and enforced RoE prerequisites as the CLI, then rely on the runtime's own admission on each tool call. The page and run ticket are separate capabilities: reading a session never authorizes execution.

While a planning run is pending or running, scope controls are disabled and the native host rejects child replacement or disconnect. A polling failure leaves the run state unknown. The UI can discard the ticket only after the host confirms that its child process exited; it does not turn a transport error into a successful or cancelled run. This recovery path is still lossy with the current in-memory server and must be replaced by durable local storage before release.

The Quantum API's rollback cancellation returns HTTP 202 and deletes the run record asynchronously. The desktop keeps a local cancel-requested state while the server still reports an active run. It treats a later 404, bracketed by a signed session read, as a rolled back action: an acknowledged cancellation rather than a server RunStatus value. A 404 on ordinary polling remains an error, so an unrelated missing run cannot look cancelled.

## Release acceptance

Measure a real session from creation through progress, pause/reconnect, finding source and restart in a packaged Windows WebView2 app. Verify scope, ownership, workspace replacement, bounded payloads, cancellation, model/tool grants, optional tool availability, artifact provenance, local persistence and a signed installer/update. Preserve local profiles during upgrade. Audit licenses and assets and publish the source with matching binary receipts. Hosted CI is not an acceptance substitute while account billing prevents Actions from running.
