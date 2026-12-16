# Chat-first engagement architecture, candidate A

## Decision

Use one durable work record and one Quantum conversation per engagement. A Decepticon coordinator graph routes each turn through an interview branch or an execution branch. The interview branch has no target-facing tools and cannot publish `plan/roe.json`. The native host accepts an operator-confirmed RoE and stores its exact bytes. The execution branch rechecks that document and the live OpenShell binding before it can call a target-facing tool. The React app presents one chat throughout. Its adjacent panels show a structured scope review, run progress, findings, and evidence.

The internal work ID is immutable and generated when the user sends the first chat message. A readable title can be set during the interview and renamed later. The internal engagement slug can be `work-<uuid-hex>`, which satisfies the Go launcher's lowercase slug form. Keep the slug out of the primary UI. Store it in `engagement_name` for compatibility with existing run scope checks, and keep the title in separate metadata. The canonical work directory is `$DECEPTICON_HOME/workspace/<slug>` (normally `~/.decepticon/workspace/<slug>`), so desktop, CLI, and TUI open the same engagement. Native app data holds only UI preferences and installation state. Never rename a workspace because doing so changes the existing OpenShell binding identity.

## Alternatives

| Shape | Strength | Cost | Decision |
| --- | --- | --- | --- |
| One `decepticon` Quantum thread with an explicit phase router and distinct interview/execution agent graphs | The transcript, checkpoint, run IDs, and work identity remain under one thread. The backend can enforce the phase even if a client bypasses React. | Requires a graph router and a durable approval state. Existing `decepticon` registration must change. | Choose this as the target architecture. |
| A Soundwave setup thread linked to a Decepticon execution thread, rendered as one timeline | Reuses today's graphs and the desktop's planning transport. | Two checkpoints and run histories must be stitched. Context transfer can omit details or mix authority with model prose. The UI would imply one conversation while the runtime has two. | Accept only as a short-lived migration bridge, with explicit linked-thread provenance. |
| Restart a per-engagement server after approval and swap the graph registered as `decepticon` | Can keep one assistant ID in the API. | The checkpoint schema and in-flight run change under the same ID. Restart recovery and queued work become hard to reason about. | Reject. |

The current desktop path implements the second shape for Soundwave, not the chosen design. `clients/desktop/src-tauri/src/owned.rs` creates Soundwave threads and permits only that planning role. `runtime/quantum-agent/src/bin/server.rs` registers Soundwave and Decepticon separately. `runtime/quantum-agent/src/operator_api.rs` reports every role except Soundwave and Blue Cell as execution. These are code changes, not labels to hide in the UI.

## Domain model

```text
WorkId              immutable UUID, owned by the local host
EngagementSlug      stable internal slug derived from WorkId; maps to one workspace
WorkTitle           mutable display text, never an authorization field
ConversationId      one Quantum thread for WorkId
ScopeCandidate      version, source transcript refs, normalized targets, exclusions,
                    machine policy, window, author notes, SHA-256 of canonical bytes
ApprovalReceipt     WorkId, candidate digest, exact RoE byte digest, operator action,
                    timestamp, local profile identity, policy compiler version
ToolGrant           WorkId, capability ID, scope digest, expiry/revocation state
SandboxBinding      WorkId, RoE digest, OpenShell workspace/name, gateway sandbox ID,
                    policy digest, runtime generation, observed health
RunTicket           WorkId, conversation ID, run ID, run status, event cursor
```

Store authorization, sandbox observation, and run state separately. In particular, `Approved` does not mean that an OpenShell sandbox exists, and a stopped process does not mean that the last run succeeded. Parse UI, CLI, TUI, and model proposals into these types at the boundary. The model may propose a `ScopeCandidate`; it cannot create an `ApprovalReceipt` or `ToolGrant`.

## State transitions

```text
No work --first user message--> Interviewing
Interviewing --structured proposal--> Reviewing(candidate vN)
Reviewing --operator edits--> Reviewing(candidate vN+1)
Reviewing --operator confirms exact digest--> Approved
Approved --OpenShell policy created and verified--> Executable
Executable --run accepted--> Executing
Executing --pause/interrupt/cancel/finish--> Executable or NeedsAttention
Approved/Executable --window expires or binding changes--> NeedsAttention
Any nonexecuting state --archive--> Archived
```

The durable authorization state is `Draft | Reviewing | Approved | Archived`. `Executable` is a derived observation of the RoE, window, required grants, and a verified sandbox binding. Run status is a separate enum with `Unknown` for a disconnected observer. A reconnect reads the run record and checkpoint; it never infers completion from SSE close. `NeedsAttention` is a UI projection of an expired window, changed file, failed binding, or unknown run. It is not another approval flag.

Create the work record and workspace under the canonical Decepticon home before the first model call. If that call fails, the empty work and first user message survive. A draft has no RoE, no `.started` marker, and no OpenShell sandbox. The coordinator asks for the intended outcome, authorization source, target candidates, exclusions, dates/window, sensitive destinations, and optional capabilities. It summarizes uncertainty as questions. A structured `propose_scope` operation writes only a candidate. The UI renders the exact normalized target sets, excluded sets, window, and compiler warnings. Dropped invalid patterns appear explicitly. The user can edit the draft in a structured panel without leaving the chat. Approval is a separate native action against the displayed candidate digest.

## Authorization and sandbox boundary

The host calls one shared Rust engagement service to normalize targets and compile the machine policy. Match `packages/decepticon-core/tests/testdata/roe-target-vectors.json`. The existing Go wizard in `clients/launcher/internal/engagement/scope_targets.go` and `direct_scope.go` provides behavioral parity, including explicit wildcard apexes and the seven-day default, until the shared Rust service replaces its authoring path. The `/roe/validate` endpoint in `runtime/quantum-agent/src/operator_api.rs` checks document shape; it does not prove the machine policy is compilable. Run the Rust OpenShell policy compiler and time-window checks before approval. Do not turn an authorization reference string into proof of legal authority.

Publish `plan/roe.json` from the exact confirmed bytes through the trusted host. Use a same-directory temporary file, flush it, and link or rename with no replacement. Refuse a symlink or reparse point for the work directory, `plan`, or destination. The agent's interview filesystem remains read-only for that file. The approval receipt records the file digest. After the first execution admission, keep the scope immutable. A changed target set creates a new engagement. If pre-execution edits are supported, require a new candidate and approval before any sandbox is provisioned. The `.started` marker from `clients/launcher/internal/engagement/lifecycle.go` is presently written at launcher-to-TUI handoff in `clients/launcher/cmd/start.go:505`, even before target execution. That would lock a chat interview if a TUI opens an unscoped work. Migrate that call to the shared Rust admission transition after RoE approval and before the first target-facing run; make it idempotent for both clients. During mixed-version rollout, the launcher must refuse to hand off an unapproved chat draft rather than write `.started`. Treat an existing marker as locked for compatibility, require a matching RoE and approval receipt for new works, and never silently clear the marker. The Rust service owns the authoritative transition and checks the file digest on each admission.

Only one admitted OpenShell execution sandbox belongs to an engagement. Bind the stable work directory and approved RoE digest to the gateway sandbox ID and verify the exact policy on every attach and target-facing call. Distinct WorkIds get distinct workspace directories, sandbox names, runtime namespaces, files, processes, and credentials. A sandbox with a mismatched label, generation, image, or policy is never silently adopted. `runtime/quantum-agent/src/sandbox/roe.rs` already hashes the workspace path and RoE/policy hashes into a sandbox name; `sandbox/local.rs` caches bindings by the same identity. The native path must also resolve the virtual `/workspace` to that work's real directory before `read_workspace_policy` runs. The current desktop only binds Soundwave's planning root in `clients/desktop/src-tauri/src/owned.rs`; this is insufficient for execution.

The current `PublicWebSandbox` creates a separate `dcptw-…` OpenShell sandbox (`runtime/quantum-agent/src/sandbox/public_web.rs`). A strict one-sandbox desktop profile cannot use that helper. Move optional browser and public-web commands into the admitted engagement sandbox under its reviewed egress policy, or withhold them until that path exists. Ghidra and BloodHound run in the same engagement sandbox if supported by its image and resource budget. Any required external companion process must have its own per-engagement storage and credentials and must not create another OpenShell execution sandbox. The UI offers explicit grants; the host stores and revokes them. The runtime checks the grant and the current RoE at tool invocation. Chat text cannot enable a capability.

## Ownership and APIs

| Owner | Writes and decisions | Reads and projections |
| --- | --- | --- |
| Tauri native host | Work creation, local paths, approval receipt, tool grants, child process, startup secret, package identity | Signed Quantum pages, process and sandbox observations |
| Rust engagement service | Target normalization, RoE schema/policy preflight, create-only publication, approval transition, sandbox identity contract | Candidate and approval state for every client |
| Rust Quantum | One coordinator conversation and per-run checkpoints, branch selection, event log, findings/evidence, runtime tool admission | Scope digest and grants from the trusted service |
| React desktop | First-message chat, review card, run and finding views | Opaque IDs and bounded typed projections only |
| CLI/TUI | Same candidate, approval, execution, and recovery operations through the Rust service | Terminal presentation; the TUI may call its entry `Plan`, while desktop has no mode switch |
| Go launcher | Model, credentials, local gateway and image setup; migration entry to an existing work | No new RoE authoring after CLI/TUI parity is verified |
| MCP and skills | Propose and inspect; bounded read access | Approval requires a trusted operator client action outside the agent tool surface |

The host starts one owned Rust process per active work, or one process that exposes strictly separate work contexts if a later measurement proves that more efficient. Start with one process per work because it gives each work a separate port, secret, profile directory, and SQLite database. CLI/TUI and desktop must attach through the same canonical work service and directory, with a single-writer lock and a read/subscription path for the other client; they cannot each start independent writers for the same engagement. The host can suspend inactive work without deleting its sandbox. A global work index can be reconstructed from per-work manifests; avoid one mutable JSON file shared by every process.

## Persistence and restart

Persist the work manifest, candidate/approval records, Quantum metadata and runs, checkpoints, event cursors, findings, evidence revisions, and tool grants under one per-work directory. Use SQLite transactions with WAL for metadata and a SQLite checkpointer/store, or add a SQLite `MetaStore` to the Quantum API. One process owns the database writer for an active work. File artifacts use content digests and atomic replacement where mutation is allowed. `quantum-agent-api` 0.0.1 currently has in-memory or Postgres `MetaStore`, while `quantum-agent-checkpoint-sqlite` covers checkpoints and store only. `devstate::Persister` saves every ten seconds and on graceful shutdown; it does not meet crash durability for desktop work. Treat it as a development bridge, not the release store.

On restart, enumerate and validate per-work manifests and directory identities. Reopen the database, compare `plan/roe.json` with its approval digest, inspect the gateway sandbox by exact binding ID, and recover the last run from its durable record. Do not automatically continue target execution after an app crash. Show the previous run and ask the operator to resume if the approved window still permits it; keep the runtime's tool-level RoE checks. This requires an explicit desktop recovery policy because the current Quantum API can recover active runs at server startup.

## Delivery order and evidence

1. **Contract PR.** Add the domain state machine, exact approval/sandbox invariants, versioned API schemas, and cross-language golden vectors. Show a local test that existing Go/Python target cases match the Rust service. Do not ship the partially written native draft command from PR #1365 until this contract is fixed.
2. **Setup coordinator PR.** Add the interview branch under the `decepticon` graph with no execution or subagent tools, a structured candidate operation, and one conversation checkpoint. Test direct API calls that try to start an execution branch without an approved RoE; no sandbox should be created. Test approval transition on the same thread.
3. **Durable work PR.** Add per-work SQLite metadata, checkpoint/store, manifest and crash recovery. Kill the server after an acknowledged message, restart, and read the exact transcript, run status and candidate. Test duplicate first-message requests and a partial approval write.
4. **Sandbox PR.** Bind one OpenShell execution sandbox per approved work. Run two concurrent local works against a real gateway. Verify distinct sandbox IDs and that A cannot read B's file, process state, credentials, or out-of-scope target. Verify a replaced policy or sandbox is refused. Eliminate desktop use of `PublicWebSandbox` before claiming the one-sandbox invariant.
5. **Client PRs.** Wire chat, review and grants into desktop; then migrate CLI/TUI to the same service and remove Go engagement creation after parity. MCP/skills expose proposal and read operations. Verify desktop-created work appears in the TUI picker and TUI/CLI activity appears in the same desktop transcript and findings, with concurrent attach and single-writer behavior. Drive the packaged Windows app through first message, interview, review, approval, run, restart and finding inspection at desktop size. Record native artifact hash and canonical per-work paths.
6. **Release PR.** Verify optional browser, Ghidra and BloodHound in the admitted engagement sandbox. Inspect their disabled state and revocation. Measure startup, memory per work, and concurrent-run overhead against a main baseline before setting performance limits. Sign and test install/update while preserving existing work data.

Each PR needs its own local verification record and `CHAGELOG.md` entry. Keep the current desktop and owned-server PRs draft until their contracts and tests satisfy their stated scope. GitHub Actions are unavailable under the account's billing limit; no CI pass should be claimed. The overall product is complete only when the installed app and the migrated OSS clients use the same verified work, RoE, run and sandbox identities.

## Risks and open decisions

- The Quantum graph library must support routing two agent graphs into one durable conversation without losing checkpoint/message semantics. Prototype this before committing to the router. If it cannot, use linked threads with explicit provenance while upstreaming the needed graph support; do not claim a single runtime thread.
- OpenShell's policy/image format may not fit browser, Ghidra and BloodHound in one sandbox. Measure image size, startup, tool behavior and isolation with a real gateway before promising all three in the initial installer.
- Decide whether an existing legacy engagement can be imported into the new per-work directory without changing its authorized path, RoE digest or sandbox binding. Migration must preserve the original path identity or require a fresh review.
- The setup interview may need a model before any work record exists. The Go launcher's model configuration remains the prerequisite; the first chat creates the work record before invoking that model.
