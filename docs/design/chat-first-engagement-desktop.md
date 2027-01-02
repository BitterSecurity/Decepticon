# Chat-first local engagement architecture

Status: target design, partially implemented. The host-owned Rust work store,
local service and per-home lease have merged; the chat, approval, execution,
one-sandbox and native desktop journey have not passed the product gate. This
document defines the target for the separate, public-source Decepticon desktop
app and the OSS Rust migration.
The existing CLI, TUI and launcher continue to work until their replacement
passes the gates below. The app is local-only; SaaS is a product and interaction
reference, not a runtime dependency.

The native boundary and interaction decisions are grounded in the
[desktop visual baseline and SaaS source audit](desktop-reference-audit-20261216.md).

## Product contract

One work item in the desktop is one engagement. A user starts it by writing in
chat. If scope is missing, the Decepticon coordinator asks for the target,
exclusions, authorization reference, time window, intended outcome and relevant
limits. It prepares a proposal and displays the normalized machine RoE in an
in-chat review card. The operator edits or explicitly approves that exact
proposal. Only then can execution start. The chat stays visible beside progress,
specialist activity, findings and evidence. Switching work items preserves
their state and active runs. No desktop Plan-mode switch is required.

The desktop uses a native host and a React renderer. The host owns local process
identity, work selection and operator actions; the renderer presents typed
projections. The public OSS source includes both. Glass agent avatars and native
window effects are presentation details and confer no role or tool authority.
Map the current registered agent catalog to distinct glass avatars inspired by
`open-bot-avatar`; generate the displayed roster from the catalog so a role
count change does not leave a nameless agent. Use SaaS run and finding views as
interaction references without copying its cloud tenancy model. Optional
browser, Ghidra and BloodHound controls appear only when that work has the
required grant and its runtime is actually available.

## Choice: one work timeline, two purpose-bound conversations

Use a dedicated **Decepticon intake coordinator** Quantum graph before approval
and the Decepticon execution graph afterward. Intake has a logical work-owned
conversation pinned to its purpose and workflow revision. Its tool-free graph
is invoked from the complete bounded `WorkStore` transcript, which is its sole
durable conversation checkpoint. Execution has a separate Quantum saver thread
and immutable workflow pin. A durable, engagement-owned event stream projects
both conversations and transition events as one chat. The handoff links them
and records the approved RoE digest; it never turns an intake message into
authority. The UI can label a specialist's message without confusing that
specialist thread with the work's main conversation.

This fits today's static graph registry and the accepted
[engagement session contract](engagement-session-contract.md), which keeps Plan,
Red and Blue threads separate and requires a new execution thread to change an
execution workflow pin. The current Decepticon graph has execution tools;
calling it with missing RoE is not a safe interview implementation. The intake
graph must have no shell, browser, target network, subagent, OPPLAN, sandbox or
filesystem-write capability. It may ask questions, read bounded local work
metadata and submit structured scope proposals. It uses the Decepticon persona
and model routing, rather than relabeling Soundwave. Soundwave remains available
for optional planning where its workflow is useful, without controlling RoE.

A single Quantum thread with a phase router would avoid transcript projection,
but would require new checkpoint, tool-set and workflow-pin semantics. Revisit
it only if a measured Quantum prototype demonstrates safe purpose transitions
and preserves historical checkpoints. Do not mutate a graph under a live thread
ID to simulate the transition.

## Domain identity and authority

| Value | Owner | Rule |
| --- | --- | --- |
| `WorkId` (engagement identity) | Rust engagement service | Immutable generated slug in the current `WorkStore`, used for `$DECEPTICON_HOME/workspace/<slug>`; the later Quantum `engagement_name` binding must use this same identity, never the title. |
| Display title | Operator/client | Mutable label, never part of authorization or sandbox identity. |
| Workspace | Trusted local service | One canonical directory, mounted as `/workspace` for that work; desktop, CLI and TUI discover the same root. |
| Trusted work state | Rust engagement service | `$DECEPTICON_HOME/state/engagements/index.sqlite` for work identity, timeline and approval receipts, plus `$DECEPTICON_HOME/state/engagements/<slug>` for checkpoints and protected objects; neither is mounted into an agent or OpenShell sandbox. |
| Scope proposal | Intake coordinator or operator | Versioned candidate with exact preview bytes and digest; no execution authority. |
| Approval receipt | Trusted operator channel | Binds work ID, candidate and exact RoE digests, operator action, time and local profile identity; the model cannot create it. |
| `plan/roe.json` | Trusted service | Create-only approved machine RoE; agent tools cannot edit or replace it. |
| Conversation IDs | Rust work service and Quantum | One logical intake conversation pinned in the work index and, after approval, one Quantum execution thread per selected workflow; both bound to the work. |
| Run IDs | Quantum | Attempts on those threads; distinct from work and message IDs. |
| Sandbox binding | Rust runtime plus OpenShell | One admitted sandbox ID for the work, bound to canonical path, RoE and effective policy/image revision. |
| Capability grant | Trusted operator channel | Revocable, work-scoped permission; cannot widen the RoE. |

The default Decepticon home resolves as the launcher does in
`clients/launcher/internal/config/config.go`. Native app data stores window and
installation preferences, not another copy of engagements. Existing Go-created
workspaces are discovered in place. An imported legacy RoE and `.started` marker
must be classified explicitly; importing never rewrites their path or approval
bytes and never invents a modern approval receipt. Refuse a workspace whose
canonical path, symlink/reparse components or owner binding cannot be trusted.
The host resolves both the workspace and trusted state from the same slug.
Only the workspace is mounted at `/workspace`. The trusted state contains the
work database, approval receipts, proposals, grants and Quantum checkpoints. The
agent receives none of those paths or the host's database credentials.

The local service provides a versioned API for work creation/listing, chat turns,
scope proposal and preview, approval, run control, timeline pages, findings and
grants. Clients pass opaque IDs rather than host paths. The native host and
terminal clients hold operator capabilities; model-callable tools cannot reach
approval or grants. Signed loopback page tokens are restricted to one owned
child, engagement, conversation, operation set and expiration. A request must
still verify server and work ownership before disclosing transcript content.
Approval uses a native or terminal action channel that is unavailable to model
tools and ordinary read/chat page tokens. The service mints the scope-bound
receipt only after that action; a renderer-supplied boolean is insufficient.

## State machine

Authorization state and run state are separate. `Ready` is derived from actual
RoE, current window, grants and a verified live OpenShell binding; it is not a
stored approval flag.

```text
Absent --first message committed--> Provisioning
Provisioning --paths created and verified--> Interviewing
Provisioning --path conflict--> NeedsAttention
Interviewing --proposal--> Reviewing(v1)
Reviewing(vN) --edit or new proposal--> Reviewing(vN+1)
Reviewing(vN) --operator confirms exact digest--> ApprovalPending
ApprovalPending --RoE file published and verified--> Approved
ApprovalPending --file or receipt mismatch--> NeedsAttention
Approved --policy provisioned and live binding verified--> Ready
Ready --execution run accepted--> Running
Running --pause/cancel/finish/fail--> Ready or NeedsAttention
Approved/Ready --scope, window or binding invalid--> NeedsAttention
Nonrunning work --operator archives--> Archived
```

The first message, generated work ID and client request ID commit in one
SQLite transaction as `Provisioning`. The service then creates and verifies
`workspace/<slug>` and `state/engagements/<slug>` outside that transaction.
Only verified paths advance the work to `Interviewing` and permit a model call.
On restart or an identical request retry, the service reconciles a
`Provisioning` record against those exact paths. It creates a missing path,
but never adopts or overwrites an unexpected path or symlink. A conflict stays
visible as `NeedsAttention` for operator repair. The request ID returns the
existing work only if its first-message bytes match; it cannot create a
second work. A failed model call leaves a recoverable draft. Proposals live in
the service database, never at `plan/roe.json`. Preview shows accepted targets,
rejected inputs, exclusions,
window, machine policy and compiler warnings. The operator approves the
specific digest shown. Any edit invalidates the previous digest. The service
normalizes targets against the shared RoE golden vectors, validates the full
document and compiles the OpenShell policy before accepting approval. Today's
Go launcher writes a minimal `engagement_name` + `machine_enforcement` RoE;
Rust `/_decepticon/roe/validate` requires a fuller document with dates,
engagement type, testing window and authorization reference. The first contract
PR must reconcile these formats, identify legacy input explicitly, and test
that the validated bytes are the bytes eventually enforced. The current Rust
endpoint cannot be assumed to validate Go output. A string authorization
reference is a record, not proof of legal authorization.

Path publication uses a random work nonce held in the host database. For each
path, the service creates a sibling temporary directory, writes and flushes a
marker containing the work ID, nonce and path kind, then renames the directory
to its final name with a platform no-replace operation. A plain POSIX `rename`
can replace an existing empty directory and is forbidden here. If no atomic
no-replace operation is available, publication fails closed. The service
flushes the published directory and its parent metadata before advancing the
database state. An occupied final path is a conflict, even when it is empty.
Recovery accepts a final directory only when its marker
matches the database and the path passes canonical and symlink checks. It can
finish a missing sibling path after a crash. A temporary directory left before
rename is not a registered work path. The marker checks identity; it grants no
RoE or execution authority. A marker in the agent-visible workspace may be
changed by an agent later, so admission still checks the protected database,
approved RoE and live sandbox binding.

The authoritative approval receipt and exact RoE bytes live in the host work
database. The trusted operator action commits both with an `ApprovalPending`
state before the service publishes the create-only `plan/roe.json`. Recovery
creates a missing file from those committed bytes or verifies an existing file
against the receipt, then advances to `Approved`. A mismatched file or receipt
blocks execution as `NeedsAttention`; a per-work receipt export is only a
projection. Guard path components against symlinks and reparse points. Mark
`plan/.started` only at the first execution
admission, after approval; the marker is an immutable scope lock, not proof that
a run completed. Current Go `start.go` calls `MarkStarted` when handing off to a
client, before a chat interview. That call must move behind the shared Rust
transition. A mixed-version launcher must not lock an unapproved draft.
Legacy started work remains locked; scope changes create a new engagement.

Execution reads the approved RoE and binding on each target-facing admission.
Approval alone cannot create execution authority or infer sandbox health. An
expired window, changed file, missing grant or policy mismatch blocks dispatch.
The sandbox must be unable to change `plan/roe.json` through its shell as well
as through filesystem tools. Prove that with a live denied-write test before
admitting execution. A digest check detects tampering but does not replace
write protection.
The service never automatically replays a side-effecting tool call after a crash.
An uncertain in-flight run is shown as uncertain until the operator resolves it.

## One OpenShell sandbox per engagement

An unapproved work has **zero** OpenShell sandboxes. An approved work may have
**one active** OpenShell sandbox. Its stable binding includes canonical workspace
path, exact approved RoE hash, compiled policy hash, image and gateway identity.
Reattach verifies the live READY runtime and effective policy as well as the
cached hash. A mismatched binding fails closed. Reprovisioning stops and removes the old
sandbox and verifies its absence before a replacement is admitted. Distinct
engagements get distinct directories, sandbox IDs, credentials and process
state. The optional tool grant never expands egress beyond machine RoE.

The current `PublicWebSandbox` creates a second `dcptw-*` sandbox. The new local
work path cannot call it. Public-web search/fetch and browser must run through
the admitted engagement sandbox under a reviewed egress/capability policy, or
remain unavailable until that is implemented and live-tested. This changes
the boundary in [ADR-0020](../adr/0020-public-web-openshell-boundary.md): public
web egress must remain limited to a fixed web command, while the agent shell
stays restricted to RoE destinations. A live test must prove the binary rule
cannot be bypassed by the shell or browser. The first Ghidra and BloodHound
adapters must run inside the work's admitted sandbox. A companion process
outside it needs a separate design and live confinement proof before use.
Their UI must reflect actual availability and revocation.
The legacy shared Docker sandbox path cannot silently serve this work flow.

### Optional instruments in the work sandbox

The desktop offers Browser, Ghidra and BloodHound as work-scoped instruments.
An instrument has a saved operator choice, a work-scoped grant, and an observed
runtime state. None of these alone makes the instrument ready. The native work
service reports `disabled`, `requested`, `provisioning`, `ready`, `degraded` or
`revoked` from its current grant and sandbox observation. The renderer can open
a live instrument only in `ready`. It shows the reason and a retry action for
`degraded`, without creating a second work or sandbox.

The grant binds the work ID, approved RoE and policy digests, instrument name
and allowed operations. The host rechecks that binding before it starts a
process, issues an agent tool call or opens an operator view. Revocation stops
new calls and closes the operator view. It does not delete recorded evidence.
Changing the RoE invalidates the grant; an installed binary cannot restore it.

The Browser implementation already uses the `obscura` provider inside the
sandbox image. Its profile and cookies belong to that work. The browser's
network requests must pass the same OpenShell egress policy as shell requests.
Obscura currently allows private-network targets; the Rust browser tool checks
URL syntax rather than the target RoE. A live negative test must block denied
DNS results, redirects, subresources and private targets from the browser
process before Browser can be `ready`. A saved screenshot or page capture
becomes evidence only after the work service records its path, digest and
source run event. The user can turn Browser off
without changing the other work's browser state.

Ghidra and BloodHound need separate runtime adapters inside the work sandbox.
The desktop cannot offer a live tab until the adapter proves its process,
storage, credentials and policy belong to the selected work. Its access token
stays in the native host; the renderer receives an expiring, view-scoped
connection. Closing the tab does not stop the agent's work, while revocation
does stop future agent and operator access.

A future companion design must name a host-owned broker between the work
sandbox, companion and operator view. It must confine the companion's egress,
filesystem and process namespace to the same work and prove denied cross-work
paths, credentials and network calls. Without that proof, companions remain
unavailable and cannot be reported as `ready`.

The SaaS run console derives most instrument tabs from overall runtime state
and provisioned capabilities. Companion status and live-view observations use
separate paths. The local desktop needs a direct work-scoped observation before
it reports `ready`. It must not copy the Cloud remote-desktop URL or plugin
installation flags as authority. A local test must switch between two active
works and prove each instrument retains only its own process, profile, output
and connection token.
Until those adapters and isolation tests exist, show Ghidra and BloodHound as
unavailable instead of rendering an empty live panel.

## Persistence and observation

Keep the authoritative work list and ordered message/event timeline in
`$DECEPTICON_HOME/state/engagements/index.sqlite`. This lets the first message,
generated work ID and client request ID commit in one transaction. A retry with
the same request ID must return the same work only when its input matches.
Store each work's Quantum checkpoints and large protected objects in
`$DECEPTICON_HOME/state/engagements/<slug>`. The central database owns approval
receipts and grants. Neither path is
inside the sandbox mount. Keep operator-visible artifacts in the canonical
workspace. Treat their contents as untrusted until the host records and verifies
their digest. Add a SQLite Quantum `MetaStore` adapter: the current API has
memory/Postgres metadata and SQLite checkpoints, while the development
persister's periodic snapshots do not establish crash-durable chat. Use SQLite
WAL, migrations and one active service writer for the work database. Serialize
transitions per work and offer read/subscription access to other clients. Do not
let desktop and TUI open separate writers. Backup runs only while all owned
runs and sandboxes are stopped and the service holds its write lock. It
snapshots the central database and each checkpoint store using SQLite's backup
API, then copies referenced protected objects and every canonical work
workspace, including the approved RoE, findings, evidence and user notes. It
enumerates every workspace path and file type before and after the copy, and
compares both inventories with the copied tree. It also checks each copied
file's hash against its source after the copy. A new, removed or changed entry
aborts the backup before the manifest is published. Restore verifies the manifest,
the approved RoE digest and every database-referenced artifact before any run
is admitted. A missing or changed file leaves the work in `NeedsAttention`.
An uncoordinated copy of live files is not a valid backup.

The timeline uses a committed per-work sequence and source references
`{thread_id, run_id, message/event_id}`. It has an explicit handoff event. Page
cursors are repeatable; SSE event IDs describe live delivery and are not
transcript indexes. A dropped connection never means a run finished. Findings
and evidence link to the execution event that produced them and retain their
verification status; model prose alone is not a verified finding. On restart,
the service checks the manifest, RoE digest, database state, checkpoint and
live sandbox before accepting another run. Opening another work never stops an
active one. A supervisor keys owned processes and secrets by work ID, with a
bounded concurrency policy and orphan recovery.

### Findings and evidence as committed work records

The unmerged desktop findings chain around draft PR #1434 reads `Finding` and
`Evidence` run events. That draft stores those event variants, while its live
runner emits only progress and assistant text. Current `main` has no desktop
findings view. The event stream cannot be the source of truth for a finding.
The Rust artifact model already defines document UUIDs, revisions,
content hashes and links; its mutation and publication path is being developed
for search sessions. Reuse the `ArtifactRegistry` model and publication rules
in a new work-owned trusted store. The current search checkpoint registry is
not shared with a work. Any migration from it must name the source session and
preserve document IDs, revisions and hashes. Do not introduce a desktop-only
finding database or parse model replies for result cards.

A committed finding is identified by `{work_id, document_uuid, revision}`.
The trusted service records its canonical path, content and rendered Markdown
hashes, source run intent and generation, author, result kind, severity, evidence
references and publication state. It reads only the selected work's registry.
An agent may create a draft and propose a commit through its admitted work
binding. The service validates the current claim and RoE, checks the artifact
and evidence paths, and saves an immutable protected revision and evidence
copies with hashes in a pending state. It publishes the canonical workspace
projection with an idempotent create-only operation and checks the published
hashes. Only then does the host writer commit a database transaction that marks
the revision visible and appends its notification to a durable outbox. A crash
after file publication but before that transaction leaves a pending revision.
A retry checks the equal bytes and completes the transaction. A failed or
conflicting publication never appears as a complete result. The outbox emits a
run event that references the revision, not raw tool output or a second content
copy. The draft chain's `append_run_event` accepts only a claimed run, so the host
needs a separate idempotent artifact-notice insertion. It checks the immutable
work, run intent and generation binding and can finish after the run ends.
Replays dedupe by the work, document and revision tuple.

`verification_status` in agent-authored frontmatter is an assertion. Show it
as such until an independent verifier receipt binds the same revision and
evidence hashes. Distinguish agent verification from operator review. A later
committed edit creates a new revision and does not inherit either receipt. The
detail view reads the protected immutable finding and evidence copies. It
labels an unavailable, changed or unsafe workspace original as needing
attention. It never substitutes that mutable file for the protected copy. Do
not infer verification from a successful structural `check_finding_report`
call or from the `Finding` run event alone.

Legacy `findings/*.md` files can be offered through a separate read-only import
path. Accept only canonical filenames, bounded regular files and held
work-owned path components. Reject symlinks, Windows reparse points, oversized
files and changed files during a read. Show malformed documents as import
errors, not an empty result set; imported text has no modern run or verifier
receipt until the operator reviews and imports it. The desktop must not infer
which run wrote a legacy file from its modification time.

Verify the contract with two concurrent works, a failed publication followed
by restart and retry, a changed finding revision, missing or swapped evidence,
an interrupted write, malicious paths, symlinks and reparse points. The same
work-scoped read API must serve desktop, TUI, CLI and MCP. The installed Windows
desktop test must inspect a real finding and its evidence after reopening the
work, while the other work remains inaccessible through that result ID.

## Migration and delivery order

Each unit is a distinct PR with a local verification record and a Proposed
entry in root `CHANGELOG.md`. A separate sync PR corrects merged status and
fills missed entries. Keep the
desktop and Quantum service preview PRs #1365 and #1368 as previews until their
authority, durability and package gates pass. The Rust work identity and local
work service portions of stages 1–2 have merged through #1480 and #1481; the
remaining stages are not thereby complete.

1. **Shared contract.** Land typed state/API and a Rust target normalizer with
   Go/Python golden-vector parity. Prove one Decepticon home and work discovery
   from desktop, CLI and TUI. Define legacy import and same-work locking.
2. **Durable service.** Add the host-only work SQLite database and per-work
   Quantum checkpoints and protected objects outside the sandbox mount. Add an
   event sequence, idempotency and crash reconciliation. Kill after the
   `Provisioning` commit, after each directory creation, after an acknowledged
   first message and at each
   approval file/receipt boundary; restart and compare
   exact transcript, proposal, RoE and run status. Exercise concurrent clients.
3. **Intake and approval.** Add the no-execution coordinator graph, structured
   proposal and trusted approval action. Migrate Go's early `.started` write and
   CLI/TUI engagement authoring to the shared service. Direct API tests must
   prove intake cannot dispatch execution tools or create an OpenShell sandbox.
4. **Execution and isolation.** Add the verified work-to-sandbox binding and
   intake-to-execution handoff. Run two works concurrently against a real
   OpenShell gateway; prove distinct IDs and denied cross-work file, process,
   credential and network access. Prove the sandbox cannot read trusted state
   or write `plan/roe.json`. Check policy/image drift and failure recovery.
   Remove the second public-web sandbox path from this flow before calling the
   one-sandbox guarantee complete.
5. **Desktop and client parity.** Build the work list, continuous chat, review
   card, progress, specialist, findings and evidence views in React/Tauri. Use
   browser QA for the affected desktop flow, then verify the packaged native
   Windows app through first chat, approval, run, restart, finding inspection
   and work switch. Confirm a desktop-created work opens in TUI and CLI activity
   appears in the same work timeline. Update MCP and skills to proposal/read
   access without an agent approval path.
6. **Optional tools and release.** Qualify browser, Ghidra and BloodHound within
   the single work boundary, including disabled and revoked states. Measure
   startup, memory and concurrent work overhead against a baseline. Verify the
   installed package preserves work data across updates. Record exact local
   test and artifact results. Use exact-head hosted results when they actually
   run and keep local product measurements as the acceptance evidence.

The product gate is a real installed app and migrated OSS clients sharing work,
RoE, run and sandbox identities. Source previews, configuration checks and a
successful package build alone do not satisfy it.

The open work stack proposes chat intake, RoE review, a work-owned OpenShell
binding, Quantum run observation, an explicit Start action and local connection
setup. Individual Rust work-store and service foundations have merged, with
Linux and native Windows checks recorded in their PRs. The remaining drafts do
not change the installed product gate above. The proposed connection setting
for `obscura` is device-wide. It does not yet provide the work-scoped grant or
revocation defined here.

## Source conflicts and outstanding proofs

- `docs/design/extension-contract.md` makes Plan optional and explicit. That
  remains true for the legacy mode; this new desktop intake is an authorization
  conversation and does not silently start Soundwave planning or publish its
  documents. Update that contract when the shared service is implemented.
- `docs/design/engagement-session-contract.md` assumes existing separate Plan,
  Red and Blue threads. The projected timeline adds a work-level view without
  changing thread/run IDs; its adapter section needs revision at implementation.
- `runtime/quantum-agent/src/sandbox/public_web.rs` and the public-web ADR
  specify a second sandbox. The one-sandbox requirement requires a new policy
  and live egress proof; public web is unavailable in the new flow until then.
- Quantum API's SQLite metadata integration, the native `/workspace` mapping,
  and OpenShell's capacity for all optional tools are not yet proved. Prototype
  each before making an installer or parity claim.
