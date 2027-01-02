# Rust + Quantum Agent migration — consolidated design

Status: historical migration design. It records the proposed Rust and Quantum
Agent switch, not an inventory of the current product or a completed data
migration. The older product goal and completion bar live in
[GOAL.md](GOAL.md). For source ownership and verification after the v3.0.0
release, use the [repository layout record](repository-layout/README.md),
[saved-data boundaries](repository-layout/data.md), and
[ADR 0027](../adr/0027-assign-conversation-data-ownership.md). Those newer
records and verified code take precedence where this proposal differs. The
[phased inventory](rust-migration-roadmap.md) is another dated snapshot.
The OSS installation, CLI/TUI roles, and image boundary are specified in
[the distribution contract](oss-distribution-contract.md).

## 0. Goal and completion bar

Move backend orchestration and selected engines to Rust, and make the Quantum
Agent the single agent runtime on every supported execution path. Retain Python
domain tools behind authorized, versioned sandbox interfaces when porting them
has no demonstrated product or operational benefit.
Preserve every feature and flow on both fresh installs and upgrades. OSS users
still install and run the product with Docker. After the switch, remove the legacy
runtimes. Record memory, CPU, and disk as a disclosed comparison.
The default switch is judged by feature parity. CLI, TUI, MCP, and remaining
supported features must still work, and the default path must not fall back to
another runtime. Completion is declared only when GOAL.md conditions 1, 2, 3,
and 5 are met with real measured evidence. Resource numbers are not a switch
gate and not a completion gate. A release, deployment, or production data
deletion is a separate approval.

## 1. Proposed target and current storage boundary

The bullets below describe the original target. At the 2027-01-02 source
review, the v3.0.0 default Compose already starts the Rust Quantum server,
but the proposed single store and shared client identity have not been
established. Do not use this section as evidence that a client or stored record
has migrated.

- The host CLI and its interactive TUI mode, MCP, and desktop consume one
  Rust backend's API, events, state, and errors. Quantum Agent owns agent
  execution. The existing Go launcher and Node TUI remain a transition path
  until one host executable provides both CLI and TUI modes.
- The original distribution target was a versioned Rust server image and a
  natively buildable server binary. The v3.0.0 Compose selects the Rust
  Quantum server. A separate desktop consumer check is still needed before
  claiming that its current build uses the same backend contract. The host
  executable and image boundary are described in the distribution contract.
- Keep the existing Python packages under `packages/` during the migration.
  Quantum graphs own orchestration and call retained tools through admitted
  sandbox interfaces. The sandbox image may contain public-web and scanner
  tool payloads while their permissions remain separate. A tool bridge does
  not own a second agent runtime, and must preserve tool results, errors,
  cancellation and authorization behavior.
- The original target placed conversations, execution and checkpoints in
  PostgreSQL and proposed moving Work records there. Current
  [WorkStore](../../runtime/quantum-agent/src/work_store.rs) still uses SQLite;
  the default Compose also configures a separate SQLite database for the
  OpenShell gateway. PostgreSQL is already used for Quantum and other services.
  Removing WorkStore or consolidating databases requires a record-by-record
  mapping, authorization checks and read-back. The [data boundary](repository-layout/data.md)
  records the unresolved cases. No single-store migration is claimed here.
- The original target equated CLI engagements with desktop Work items. Current
  `WorkId` values, checkpoint thread IDs and API Thread IDs are distinct.
  `/dc/v1` resource names do not join them automatically. Cross-client access
  and any migration must be verified under the intended identity before the
  same-resource claim can be made; see [ADR 0027](../adr/0027-assign-conversation-data-ownership.md).

### Runtime code ownership during the switch

| Boundary | Owner | Rule for migration units |
|---|---|---|
| Process startup and authentication defaults | `runtime/quantum-agent/src/bin/server.rs` | Keep the binary as the process entry point. Resolve startup inputs before registering graphs; do not put scope decisions here. |
| Graph and API route registration | `runtime/quantum-agent/src/bin/server/graphs.rs` | Assemble the selected runtime bundles, role graphs and routes from trusted startup settings. Retain workflow pins and OPPLAN ownership in their domain modules. |
| OpenShell connection and graph tool wiring | `runtime/quantum-agent/src/bin/server/openshell.rs` | Read deployment settings and assemble admitted tool handles here. Engagement and public-web sandboxes may share the same image, but retain separate instances and network policies. |
| Sandbox admission, RoE and public-web policy | `runtime/quantum-agent/src/sandbox/` | Verify trusted scope and the live sandbox binding before tool use. Client input and retrieved content cannot select or widen policy. |
| Agent and workflow execution | `runtime/quantum-agent/src/agent/`, `execution_graph.rs`, `workflow/`, `opplan/` | Quantum Agent owns execution; preserve immutable workflow pins and OPPLAN state across resume. |
| Engagement and Work records | `runtime/quantum-agent/src/dc_v1.rs`, `work_store/` | `/dc/v1` exposes Thread-backed sessions, while WorkStore owns separate SQLite records. Keep both identities and stored records intact until an explicit mapping and compatibility check pass. |
| Client adapters | `clients/`, `runtime/quantum-agent/src/mcp/`, `operator_api/` | Translate authorized client requests into the shared backend contract; no client owns a second execution runtime. |

Move one ownership boundary at a time with caller and failure-path tests. A
source-tree move by itself does not qualify an OSS switch: verify the resulting
binary, image, client path, and persisted state before changing the default.

## 2. Track A — runtime migration (A0–A6)

- **A0 Efficiency measurement.** On cloud Ubuntu, measure per-container memory,
  CPU, disk, and startup time (extending the repo's product-runtime benchmark).
  Reduce the largest items first; rewriting the agent server in Rust alone only
  trims disk a few percent, so port exactly what is needed to delete the Python
  agent-server image and port the rest that the Rust and Quantum switch needs.
- **A1 System map.** Inventory entry points, call relationships, and the
  current vs. target owner of each component exhaustively. The recorded
  inventory is [system-map.md](system-map.md). That document extends the
  Stage 0 path list, the Rust port snapshot, and the workspace artifact
  map; it is not a second competing design.
- **A2 Runtime contract.** First close the default-path switch behind a
  LangGraph-compatible API, then move in stages to a first-party two-level
  contract (`/dc/v1`: Engagement > Session > Attempt > Event). The earlier
  desktop design assumed an embedded Work server and execution-record event
  parity with the TUI. That is a proposed consumer arrangement, not evidence
  that desktop, WorkStore and API Threads share an identity or a store. The first A2
  unit records that LangGraph-compatible surface in
  [runtime-contract.md](runtime-contract.md). The first `/dc/v1` stage
  records the resource contract in [dc-v1-contract.md](dc-v1-contract.md).
  The `/dc/v1` server stages, including remaining prepare, start,
  message, cancel, and live `Last-Event-ID` operations, are recorded in
  [dc-v1-server.md](dc-v1-server.md). Desktop Work execution-record
  event parity with the TUI is recorded in
  [desktop-event-parity.md](desktop-event-parity.md).
- **A3 Porting units.** Required: Quantum graphs, orchestration middleware,
  admitted contracts for every tool, and the optional Blue autobot. MCP,
  diagnostics, the existing CLI and TUI, and the skill-knowledge service must
  still work after the switch. Port a tool or embedded engine when its execution
  path, deployment, compatibility, or operating benefit calls for Rust;
  otherwise retain its Python implementation in the admitted sandbox. Client
  rewrites are not a gate. Do not gate required orchestration ports on a
  measured win.
  Equivalence is proven by
  byte-identical prompts/schemas across the scenario corpus. Use a
  record / port-per-unit / diff / gate workflow and do not mark a unit done
  before its gate passes. Track open
  obligations in [rust-port-obligations.md](../design/rust-port-obligations.md).
- **A4 Data migration (historical v3.0.0 proposal).** The proposed major-version
  change allowed a breaking data migration. It called for launcher-driven
  "migrate on consent": on
  upgrade the launcher detects existing data and asks "migrate automatically?
  yes/no". Yes migrates to Postgres (originals preserved, rollback on failure,
  resume only for verified combinations); No starts fresh (originals kept
  readable and exportable). The desktop onboarding and the CLI offer the same
  choice. This paragraph is a historical acceptance proposal, not a claim
  that the published v3.0.0 performs the migration. Preserve originals and
  verify supported combinations before changing an existing installation.
- **A5 Distribution cutover (historical release plan).** The plan compared
  source Compose with published v2.2.2 and called for qualifying
  `v3.0.0-rc.N` using the actual versioned images, Compose, and installer.
  Do not claim that the OSS distribution switched until every gate passes:
  required A3 units complete, equivalence verified, the A4 migration verified,
  CLI, TUI, MCP, and remaining supported features work, the default path does
  not fall back to another runtime, and independent review plus required CI
  green at the exact head. A6 resource numbers are not a switch gate. The
  v3.0.0 tag has since been published; this checklist alone does not prove
  its upgrade compatibility or current installed behavior.
- **A6 Performance record.** Record cloud-Ubuntu measurements, sharing
  tooling with A0, and disclose them with the GOAL.md measurement rules.
  Disclose external-service differences and the measurement boundary. These
  measurements are not a default-switch gate and not a completion gate.

### Shared workspace publication during migration

Multiple threads may share a workspace. A thread owns its checkpoint, not
the workspace. Independent document IDs must remain listed after concurrent
saves and reopen. Reject a stale revision of the same document or a conflicting
view or alias path before replacing any existing content. A retry may repair
an incomplete publication only when the surviving files prove it belongs to
that checkpoint. Preserve ambiguous files for recovery.

For [#1436](https://github.com/BitterSecurity/Decepticon/issues/1436), test
independent processes against the same storage and compare both IDs and the
bytes of each revision after restart. A cooperative local file lock cannot
establish cross-instance revision checks or protect against untrusted writers.
For [#1396](https://github.com/BitterSecurity/Decepticon/issues/1396), also
test disk exhaustion and interruption between snapshot and registry writes
on the actual backend. Keep the migration gate open until these checks pass.

## 3. Track B — historical desktop product proposal

The private desktop is independently developed. The following proposed UI and
lifecycle do not establish how its current build connects to the OSS backend.
Use an independently versioned consumer test before claiming shared identity,
stored data, or event compatibility.

Product vision: bring the usage experience of a general-purpose AI personal
assistant to Decepticon, with a Decepticon-specific backend. The base screen
structure and interactions follow a general-purpose assistant desktop pattern,
reimplemented and specialized for Decepticon. Grounding docs in this repo:
[chat-first engagement desktop](../design/chat-first-engagement-desktop.md) and
[external agents](../integrations/external-agents.md).

- **Reuse the orchestration.** The top-level chat is a Quantum `assistant`
  graph that drives the existing engagement MCP (`decepticon mcp serve`), the
  bundled skills, and the CLI — the same surface external agents use. Tools:
  list graphs, start engagement, send message, transcript/watch, engagement
  state, findings, cancel, and the blue/plugin calls.
- **Chat-first state machine.** A request like "I want to run a pentest" drives
  Absent → Provisioning → Interviewing → Reviewing → ApprovalPending → Approved
  → Ready → Running, keeping execution and approval states distinct.
- **RoE safety boundary.** The RoE interview is a no-execution intake
  coordinator graph (no shell, browser, sub-agent, OPPLAN, or file-write
  rights). Planning help is optional and does not own the RoE. An agent cannot
  grant authorization: a human must approve the exact RoE digest on a native
  review card before anything runs. During a run, only the high-risk steps the
  RoE marks are re-approved.
- **Parallel engagements.** Running several engagements at once is required: a
  single home chat plus a background engagement list, each engagement openable
  as its own side-panel chat tab (home is the parent, each engagement a child
  thread). Every card and message carries an engagement id. Per-engagement
  sandbox/workspace isolation, a concurrency cap and queue, target-overlap
  warnings, and per-engagement event streams and kill switch.
- **Mirroring handoff.** When a step needs a real person (captcha, second
  factor), the engagement pauses, an action card appears in its tab, and a live
  mirror offers take-over / hand-back, with a home summary and a global waiting
  badge. The agent drives real software and mirrors its screen; these are not
  re-implemented native panels.
- **Tool screens.** Mirrored (authenticated WebSocket, the sandbox's real
  screen). Core first (terminal, browser, files, results), then Ghidra,
  BloodHound, and C2. A new local relay gateway starts at loopback and is
  designed so remote also works, without hosting it yet.
- **Isolation.** One OpenShell sandbox per engagement; an unapproved engagement
  has zero. A tool is ready only when the work grant and the real runtime are
  both in place.
- **Onboarding (5 steps, only model connection is a hard gate).** Welcome +
  local-only notice + kill switch → connect a model (keys in the OS secure
  store, never shown, with a connection test) → detect and explain runtime
  prerequisites (Docker; no auto-install) → set up the Decepticon home (plus the
  v3.0.0 migration prompt) → the home chat.
- **Backend lifecycle (B2).** The local app manages the Docker backend directly
  (start on launch, clean up on exit); the user only installs Docker. Docker is
  detected and explained, never auto-installed. CLI/TUI/server users keep using
  Compose directly.
- **Signing and notarization (B3).** The design reserves a signing/notarization
  stage. Development and verification run unsigned (cloud Windows/macOS);
  certificates and the Apple account are secured at release-prep time. Because
  this is offensive-security tooling with a history of AV false positives,
  signing and reputation are prioritized. The actual release is a separate
  approval.

## 4. Safety boundary (consistent across clients)

- **One permission ledger.** Tool permission and scope enforcement is the single
  OpenShell in-scope + RoE boundary; the desktop, assistant, and clients add no
  separate permission layer. Contract tests include "out-of-scope rejected" and
  "RoE fail-closed".
- **Blue autobot.** Default off. Runs only on explicit enablement with a model
  selected; the code ships in the binary with no runtime package install.
- **Telemetry.** Collected only on explicit opt-in (off/basic, where the new
  basic equals the former research collection). Raising the telemetry policy id
  requires existing opt-in users to re-consent before any collection. No
  separate retention period is asserted beyond the opt-in premise and the
  no-egress safeguards.
- **Skill false positives.** Skill sources are not obfuscated (skills are normal
  text). Development machines exclude the skill path from AV; distribution relies
  on signing plus vendor false-positive reporting.

## 5. Cloud mode (future, out of current scope)

Commercialization as a cloud mode is deferred; the current scope is the
local-only desktop app plus the Rust port and single-runtime switch. The design
keeps room to extend — subject/owner fields on the API, a sandbox-provider
abstraction, and a remote-transport assumption for tool screens — without
implementing cloud-only features (SSO, multi-tenancy, billing, managed
sandboxes, proxy-key binding, or gateway hosting).

## 6. Original execution plan

The original first execution unit was Stage 0 (baseline, full map,
measurement tooling, and raw data) together with the A0 per-container
measurement. One PR carries one change and its verification evidence; a
dependent PR starts from the latest `main` after the previous PR merges, while
independent units may proceed as parallel PRs. Heavy work runs in the cloud. A
release or deployment is a separate approval.
