# Desktop and Quantum stack integration plan

Status: integration plan, 2026-12-17. This records how to bring the existing
chat-first [product contract](chat-first-engagement-desktop.md) and
[desktop visual baseline and SaaS screen audit](desktop-reference-audit-20261216.md) onto current
Decepticon OSS `main`. It does not claim the native journey works yet.

## Current boundary and decision

At the start of this plan, `main` was `cbd8074e` (merged PR #1518). The Rust
work store already commits a work identity and first message, publishes its
workspace and protected state paths, and exposes create/list/get/provision
through the private work service. A tool-free Quantum intake graph exists, but
the work service does not persist later intake turns, proposals, approvals, a
sandbox binding, or run state. The desktop needs those durable contracts before
its chat can truthfully represent an engagement.

The unmerged `feat/chat-work-guarded-daemon-starter` branch is the base of PR
#1418 and the long desktop chain ending at #1464. It has no root PR, is 133
commits ahead and 50 behind the compared `main`, and changes about 155 files.
A direct merge conflicts in work state, Rust, documentation and Windows paths.
We will reconstruct its unique behavior as reviewed slices from fresh `main`
worktrees. We will keep the old branches until each behavior is mapped to a
merged replacement, an existing main implementation, or an explicitly retired
design. We will not merge the root branch or retarget its children to `main`
without that mapping. The existing [local work service](chat-work-local-service.md)
remains the single owner of the private work state.

## State owners

| Owner | Durable authority | Consumer boundary |
| --- | --- | --- |
| Rust `WorkStore` under trusted host state | Work ID, ordered work timeline, proposal revisions, exact approved RoE bytes and receipt, one sandbox binding, run intent and observed terminal state | Only the private host service writes; model output is a proposal, never an approval. |
| Quantum saver | Execution checkpoints and committed tool results | Execution threads are pinned to work, workflow and purpose. The tool-free intake graph uses the bounded work-owned transcript as its sole durable checkpoint. Neither store grants scope or proves an external dispatch happened. |
| OpenShell gateway | One admitted sandbox identity and namespace per work | Admission verifies live identity, effective policy, RoE digest and current time. Unknown or duplicate inventory blocks dispatch. |
| Tauri Rust host | One owned `work_server` child, private authentication, native lifecycle and operator action channel | The renderer receives narrow typed commands and events, not the service secret or a direct gateway token. |
| React renderer | Drafts, navigation, context panel and visual projections | An explicit operator action confirms the exact proposal digest; UI state cannot create authority or claim a run completed. |

The approval receipt binds the work ID, transcript revision, proposal revision,
exact RoE digest and operator action. A new turn or proposal edit invalidates a
pending review. `plan/roe.json` is published only from approved bytes and is
protected against sandbox writes. The approved RoE, its active window, current
grants and a verified sandbox binding are checked at each target-facing
admission. An unapproved work owns zero sandboxes. An approved work admits at
most one stable sandbox identity; replacement requires verified retirement of
the old one. Two works must have disjoint paths, credentials and sandbox IDs.

## Dependency train

Each row is a separate task branch and PR from newly fetched `origin/main`.
The named old commits and PRs are source evidence, not automatic cherry-picks.
After a parent merges, rebase or reconstruct only a child's own behavior on the
new main and compare the old base-to-head diff with the replacement.

| Order | Publishable contract and source evidence | Exit evidence |
| --- | --- | --- |
| 1 | Work-owned ordered intake timeline, append/list/replay and migration. Source root commits `71beade1`, `6d05b3b4`, `96141201`. The first message retains its existing identity. | Real SQLite reopen, duplicate request, pagination and failed-turn recovery tests; bounded private API and stdio responses. |
| 2 | Bind the existing tool-free Decepticon intake graph to that timeline and Work ID. Source `0fc051b1`, `2539d4a1`. | Model failure/retry/restart preserves the work and does not create a sandbox or use execution tools. |
| 3 | Versioned RoE proposal, exact preview, operator approval and create-only publication using the existing Rust preflight. Source `38829719`, `511409df`, `3c04fb87`, `af2819fb`. | Stale transcript, forged action, changed bytes and crash during publication fail closed; Go and Rust RoE golden vectors agree. |
| 4 | Deterministic Work ID to OpenShell identity, one-sandbox reconciliation and optional instrument grants. Source `2aa5669e`, `fc5e3864`, `a336984d`. | Live two-work isolation, restart/reattach and policy-mismatch denial; no protected host state is mounted in either sandbox. |
| 5 | Durable run intent, atomic claim, live admission and guarded daemon bridge. Source `df00fc58`, `f91c7a81`, `428039b9`, `95f54182`, `28a493f6`. | Concurrent start, daemon failure, lost admission and crash recovery preserve one run identity. Uncertain external side effects remain uncertain until reconciled; see #1514. |
| 6 | Run events, checkpoint and execution graph path from #1418–#1430, incorporating the current graph factory #1492 before graph-policy work #1425. | CLI/TUI/MCP and desktop observe the same work, scope, event sequence and run status; execution cannot bypass the work admission path. |
| 7 | Desktop settings, findings, artifacts, instruments, repeat runs and browser frames from #1433–#1454, then shell and glass avatars from #1464. Artifact authority from #1399/#1402 and #1431/#1441/#1448/#1453 precedes a committed finding projection. | Reference desktop chat, work rail and contextual panel pass browser desktop flow, then native Tauri packaging/reopen with a real service and two works. |

PRs #1365 and #1368 are earlier previews. Preserve any unique behavior only
after comparing it to the work-owned train; close them as superseded only with
a recorded replacement. Independent repair PRs (#1492, #1493, #1494, #1501,
#1503, #1509, #1516, #1517) follow their own verification and merge gates.
Open OSS PRs outside this train still require individual architecture review;
this table is not a blanket approval or closure decision.

## Product and verification gates

The screen follows the [reference audit](desktop-reference-audit-20261216.md):
compact rail and work switcher, central conversation with a docked composer,
contextual RoE/progress/findings/evidence panel, and reference desktop focus and
draft recovery. The visible specialist roster comes from the registered agent
catalog with distinct glass avatars inspired by `open-bot-avatar`; the number
of agents is not hard-coded into authority. The Tauri host remains Rust-owned,
and SaaS is an interaction reference rather than a cloud dependency.

Each Rust slice needs focused Linux tests via `scripts/dev-rust.sh --focused`.
Path, approval and package changes also need native
Windows verification; sandbox and execution changes need live OpenShell tests
against two engagements. Rendered browser checks cover the desktop chat flow,
while the final gate is the packaged Tauri window, including restart, focus,
accessibility fallback and persisted state. Record exact head, command, result,
artifact and limitation in each PR. A green stacked diff, browser preview or
hosted CI job alone does not satisfy the native gate.

For each source branch, maintain a ledger with source commit, functional path,
destination PR and disposition (`merged`, `already-main`, `replaced`,
`retired`, or `pending`). Use `git range-diff`, path comparison and behavior
tests together; patch equivalence alone can miss rewritten functionality.
Preserve old worktrees until their unique source is accounted for. Add each
PR's Proposed entry to `CHANGELOG.md`; the separate synchronization PR corrects
merged status and fills missing entries.
