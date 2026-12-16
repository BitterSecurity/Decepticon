# Candidate B: One engagement timeline over two Quantum phases

## Decision and constraints

Recommend a shared local Rust `EngagementService` with a dedicated **Decepticon intake coordinator** graph before RoE approval and the existing Decepticon execution graph afterward. The desktop presents both as one chat and one work item. CLI/TUI and desktop open the same engagement under `DECEPTICON_HOME/workspace/<id>` (default `~/.decepticon/workspace/<id>`), not a desktop app-data copy. The native host owns windows, scoped process supervision, and OS grants; the Rust service owns engagement transitions, exact RoE bytes, durable events, Quantum threads, and sandbox binding. The model may propose scope but cannot approve it.

This uses the pstack principles **Model the Domain** (typed states), **Boundary Discipline** (authorization at host/service boundary), and **Sequence Verifiable Units** (migration gates after each PR).

## Architecture options

| Option | Shape | Benefit | Cost / verdict |
|---|---|---|---|
| A — separate intake and execution graphs, one projected timeline | Intake Quantum thread has no execution tools; approval starts an execution thread; durable service merges both with a transition event | Fits Quantum's current static graph registry; no preapproval execution capability; shared API across clients | Requires explicit handoff and transcript projection. **Recommend.** |
| B — one graph/thread with dynamic tool permissions | The same Decepticon thread gains tools after approval | Natural checkpoint continuity | Current graph factory is static by graph ID and current Decepticon role installs execution tools. Requires Quantum API changes or pervasive guards; a missed guard is a security failure. Defer. |
| C — host-side intake assistant, Quantum only for execution | Tauri/CLI can start intake independently | Smaller Quantum change | Duplicates chat semantics and model setup across clients, weakening TUI parity. Do not choose. |

Option A's intake graph is a real Decepticon coordinator persona, not Soundwave presented under another name. It uses the configured model and narrowly scoped `ask_user`, `propose_scope`, and read-only local context tools. It has no shell, network, subagent, OPPLAN, filesystem-write, OpenShell, browser, or execution skills. Current `build_agent_named("decepticon")` supplies execution workflow and subagents, so reusing it unchanged before approval is unsafe (`runtime/quantum-agent/src/agent.rs`). Quantum API `0.0.1` registers graph IDs/factories statically (`~/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/quantum-agent-api-0.0.1/src/registry.rs`).

## Domain and paths

```rust
type EngagementId = ValidatedSlug; // stable opaque id; display title is mutable metadata
struct Engagement { id, title, workspace, phase, roe, intake_thread, execution_thread,
                    sandbox_binding, run_status, event_cursor }
enum Phase { Interviewing, ProposalReady, Approved, Provisioning, Ready, Archived }
enum Roe { Missing, Proposed { bytes, digest }, Approved { bytes, digest, approved_at } }
enum RunStatus { Idle, Running, Paused, Failed, Finished }
enum TimelineEvent { UserMessage, AgentMessage, ScopeProposal, ScopeApproved,
                     SandboxStatus, RunProgress, ToolActivity, Finding, Evidence, Error }
```

Create `DECEPTICON_HOME/workspace/<id>` on first message with an opaque valid slug, e.g. `work-<random>`. Put service metadata and SQLite DB in that workspace; preserve `plan/roe.json`, findings, evidence and existing workspace conventions. `engagement_name` in RoE equals the stable ID; a human title is separate, so renaming never changes path or sandbox identity. Discover legacy Go-created workspaces by the same root and attach them without copying or rewriting RoE. Canonicalize and verify paths, reject symlink/reparse traversal, use per-work OS permissions and a single-writer lock. Existing `DECEPTICON_HOME` resolution is in `clients/launcher/internal/config/config.go`; Go creates scopes at `home/workspace/<slug>` in `clients/launcher/internal/engagement/direct_scope.go`, while the picker scans that root in `picker.go`.

The shared Rust service exports a typed, versioned local API: `create_or_open_work`, `list_works`, `send_message`, `get_timeline(cursor)`, `propose_scope`, `preview_scope`, `approve_scope(proposal_digest, operator_capability)`, `start_run`, `pause/resume`, `get_findings`, and `request_tool_grant`. Native IPC and CLI/TUI commands are adapters to this API. Model-callable tools can submit proposal content and read approved state; they cannot receive `operator_capability`. The signed owned page token authorizes only its exact child/scope/session and read or chat operations appropriate to phase, with approval supplied by a separate native/terminal operator channel. Do not expose approval by adding a model-accessible HTTP tool.

## State transitions and operator flow

1. User opens desktop/TUI and types a work request. Host resolves common Decepticon home, creates/opens a workspace and intake thread, and appends the user message. No RoE or OpenShell sandbox exists yet. If an existing approved work is opened, skip intake and show its history.
2. Intake coordinator asks for target identifiers, exclusions, dates, safety limits, contact/escalation and intended outcome in the same chat. It may produce multiple revisions of a **proposal**. Each is pure structured data in SQLite; drafts are not `plan/roe.json` and do not confer authority.
3. Service normalizes targets with the Rust port of the Go/shared vectors, shows accepted and dropped entries, and renders exact proposed machine RoE bytes. Desktop renders an in-chat review card with targets, exclusions, window, allowed actions and irreversible scope implications. TUI renders equivalent text and explicit confirmation. Any edit returns to proposal state.
4. `approve_scope` requires a current proposal digest and a user action through an operator channel. Under the workspace lock, validate the exact bytes with the same machine RoE validator, create `plan/roe.json` exclusively, record the hash and approval in a transaction/journal, and create `plan/.started` only at this approval/activation boundary. A crash or duplicate request reconciles file hash and journal; mismatches stop execution. Existing approved RoE remains immutable; changing scope makes a new engagement.
5. Provision one OpenShell sandbox from the approved workspace and policy hash, verify the live binding, then mark Ready. Provisioning may be retried idempotently. Only now create an execution graph thread and start the run. The handoff is a structured, untrusted summary of user intent plus approved RoE digest and intake transcript pointer. The service reads authoritative RoE from disk at every security boundary; model text never grants permission.
6. The timeline projects both Quantum threads plus durable scope and runtime events in causal order; the UI shows one continuous chat. Findings, evidence and progress are linked to execution events and can be opened from the same work view. Switches between works do not terminate active runs.

`Phase` and `RunStatus` are orthogonal: `Approved/Provisioning` cannot run; `Ready` may be Idle, Running or Paused; Archived cannot start. These invariants live in one Rust transition function and are tested directly. The service also checks actual `roe.json`, `.started`, sandbox identity and checkpoint state during restart rather than trusting a cached enum.

**Current lock conflict:** `clients/launcher/cmd/start.go:505` calls `MarkStarted` after service readiness on launcher-to-session handoff; `engagement/lifecycle.go` documents that marker as a scope lock. That would lock a chat interview before scope approval. Migrate launcher to choose/create an engagement shell without writing `.started`; call the shared Rust approval/activation transition only after operator confirmation. During transition, launcher must preserve the old path for already approved legacy scopes and must not start execution for a missing RoE. `clients/cli/src/commands/planMode.ts` currently treats enforced `roe.json` as approval, so imported legacy scopes need an explicit compatibility classification, never silent execution of an unreviewed proposal.

## Sandbox and optional capabilities

Exactly one **execution** OpenShell sandbox belongs to an approved engagement. Binding key includes canonical workspace path and approved policy/approval hash; the service stores its expected sandbox ID, image digest and generation, verifies live state before each execution, and fails closed on drift. Never provision a sandbox for draft edits. The current resolver and provisioning code already derives a name from path/policy and verifies binding (`runtime/quantum-agent/src/sandbox/{local,provision,roe}.rs`), but cross-work isolation still needs a live proof.

Current `PublicWebSandbox` creates a different `dcptw-*` sandbox with a separate policy (`runtime/quantum-agent/src/sandbox/public_web.rs`). This violates the one-sandbox requirement. Disable that path for the new desktop/TUI work flow until search/fetch can execute through the same admitted sandbox under the engagement's RoE and explicit capability policy. If browser, Ghidra or BloodHound cannot safely run inside that one sandbox, show them as unavailable; never quietly create a second sandbox. User grants are stored as scoped, revocable capability records and may allow tools or local integrations only within the approved RoE. They cannot broaden network targets or rewrite policy. Browser/UI exposure remains subject to explicit user action and narrow host bridge permissions. Legacy shared Docker sandbox paths require removal or strict isolation from this flow (`docs/security/sandbox-isolation.md`).

## Durability and process ownership

Use a local SQLite MetaStore plus Quantum SQLite checkpoint/store in the engagement workspace, with migrations, WAL, committed event sequence numbers, and crash reconciliation. A 10-second `devstate::Persister` snapshot is not sufficient for a user-visible durable chat; Quantum API currently offers in-memory/Postgres MetaStore, while SQLite checkpoint/store exists, so a SQLite MetaStore adapter is a required infrastructure unit. Keep raw RoE/evidence files in the workspace with hashes and atomic writes; SQLite indexes and event references them. On restart, replay committed events, reconnect to a verified sandbox, resume only safe/checkpointed runs, mark uncertain in-flight tools for operator review, and never automatically replay a side-effecting action.

The current Tauri `OwnedRuntime` holds one child (`clients/desktop/src-tauri/src/owned.rs`); selecting another work currently replaces that scope. Replace it with a supervisor keyed by engagement ID, or a single multi-work local service with independently scoped sessions. Do not share one broad page token across works. Bound concurrent processes, recover orphaned local children, and keep runs alive when a window closes or switches work. `desktop_server.rs` already binds loopback, accepts a bootstrap secret via stdin and signs scoped pages; retain child identity, executable, port and workspace checks from `docs/design/quantum-owned-local-session.md`.

## Staged implementation and gates

1. **Contract PR:** Write the state machine/API spec and normalization parity tests from `packages/decepticon-core/tests/testdata/roe-target-vectors.json`; prove legacy Go/TUI work discovery under one `DECEPTICON_HOME`, and exact RoE validation/import behavior.
2. **Rust domain/persistence PR:** Implement `EngagementService`, SQLite metadata/checkpoints, lock and journal recovery; test crash at every approval write boundary and simultaneous desktop/TUI access. No UI redesign required to validate this unit.
3. **Intake PR:** Add no-execution Decepticon graph and proposal schema; prove it cannot call shell/subagents/OpenShell before approval. Add CLI/TUI chat interview adapter and migrate launcher to delay `.started`.
4. **Desktop chat PR:** React/Tauri work list, single transcript, proposal/review card, approval action and read-only findings/progress views. Verify the affected desktop flow in browser during development and installed native app. Keep source open in the OSS repo; update `CHAGELOG.md` and instructions per repository policy.
5. **Execution/sandbox PR:** Handoff to execution graph, one sandbox lifecycle, disable or fold public-web into that sandbox, optional grants, persistent findings/evidence. Live tests with two engagements must show distinct sandbox IDs, denied cross-work files/processes/network, no second sandbox from web search, and failure on policy/image/generation drift.
6. **Release parity PR:** Locally verify shared CLI/TUI/desktop open the same work and RoE; package Windows native app, run installed 1280×800 desktop flow from first chat through approval, execution, restart, finding/evidence inspection, and work switch. Record exact build/test outcomes and limitations in each PR. Respect shared build slot and local verification because Actions may be blocked.

Do not label this architecture implemented merely because the current desktop source preview can start Soundwave planning. `clients/desktop/src-tauri/src/owned.rs` and `runtime/quantum-agent/src/bin/desktop_server.rs` establish an owned child and signed pages, but the durable intake/approval/execution/timeline contract above remains to be built. `docs/verification/rust-workspace-verifier-20261207.md` also notes that admitted `/workspace` host mapping is not yet fully demonstrated; make that an explicit live gate before claiming one-sandbox isolation.
