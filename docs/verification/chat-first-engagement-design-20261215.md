# Chat-first engagement design review, 2026-12-15

This record covers the [proposed architecture](../design/chat-first-engagement-desktop.md).
It verifies source claims and document consistency. No runtime, desktop app,
OpenShell isolation, or Windows package was tested for this design change.
The source checks below were first recorded on 2026-12-15. The
[Manul and SaaS audit](../design/desktop-reference-audit-20261216.md) was
rechecked on 2026-12-17 against the same remote main commits and supplemented
with the Security workspace screen. Present implementation status is summarized
after the historical review.

## Source checks

| Claim | Source checked | Result |
| --- | --- | --- |
| Go marks a work started before the TUI/desktop handoff | `clients/launcher/cmd/start.go:505`; `clients/launcher/internal/engagement/lifecycle.go` | The marker is `plan/.started`; moving its write is required for an unscoped interview. |
| Go and Rust accept different RoE documents | `clients/launcher/internal/engagement/direct_scope.go`; `runtime/quantum-agent/src/operator_api.rs` | Go writes `engagement_name` plus `machine_enforcement`; Rust validation requires additional dates, engagement type, testing window and authorization reference. |
| Purpose and workflow pins are thread-bound | `docs/design/engagement-session-contract.md`; `docs/design/extension-contract.md`; `runtime/quantum-agent/src/bin/server.rs` | Separate intake and execution threads fit the existing contract; one desktop timeline needs an explicit projection. |
| Public web uses a second sandbox | `runtime/quantum-agent/src/sandbox/public_web.rs`; `docs/adr/0020-public-web-openshell-boundary.md` | The current `dcptw-*` path conflicts with one sandbox per work. Its separate egress boundary cannot be removed without a live replacement proof. |
| Sandbox binding uses workspace and approval inputs | `runtime/quantum-agent/src/sandbox/roe.rs`; `runtime/quantum-agent/src/sandbox/provision.rs` | A stable canonical workspace is part of sandbox identity; a desktop-private work copy would change that identity. |
| The sandbox workdir must not hold trusted state | `runtime/quantum-agent/src/sandbox/roe.rs` policy with `include_workdir: true`; `runtime/quantum-agent/src/filesystem.rs`; `runtime/quantum-agent/src/engagement_backend.rs` | The workspace is available to agent tools, while the current filesystem adapter filters tool calls rather than proving shell-level write protection. Keep SQLite, approval receipts and secrets outside the sandbox mount; require a live denied write to `plan/roe.json`. |
| OSS Browser uses one sandbox-local provider | `runtime/quantum-agent/src/browser.rs`; `packages/decepticon/decepticon_sandbox/browser/provider.py`; `packages/decepticon/decepticon_sandbox/browser/providers/obscura.py` | The current provider registry contains `obscura`. Its process and profile live under the work's browser directory. A live two-work network and profile isolation test is still required. |
| SaaS instrument tabs use runtime state and capabilities | `apps/web/src/app/[slug]/engagements/[id]/run/console/instrument-policy.ts`; `packages/desktop-ui/src/cloud-remote-desktop.tsx` in the SaaS checkout | Browser and Ghidra tab status comes from overall runtime state and provisioned capabilities; companion status and live-view checks are separate. The Cloud websocket grant and URL are not a local desktop authority. |
| Ghidra and BloodHound lack OSS work adapters | `runtime/quantum-agent/src`; `packages/decepticon/decepticon_sandbox` | No work-bound Ghidra or BloodHound runtime adapter was found. The local desktop must report them unavailable until a scoped adapter and live isolation proof exist. |
| The work runner does not yet emit result records | `runtime/quantum-agent/src/work_store/observed_run.rs`, `runtime/quantum-agent/src/work_store/run_event.rs`, and `clients/desktop/src/work-screen.tsx` on draft PR #1434 | The stored event enum and desktop view accept finding and evidence events, but live projection currently emits progress and assistant messages. `append_run_event` also requires a claimed run, so a late publication notice needs a separate replayable insertion path. A populated result card is not yet proven. |
| Rust has a revisioned artifact model, but its mutation path is search-bound | `runtime/quantum-agent/src/artifact/model.rs`; `runtime/quantum-agent/src/search/artifact_tools.rs` on draft PR #1399 | UUID, revision and content hash exist in the Rust model. The create-only publication behavior is in draft PR #1399. Its tools use protected search checkpoint state and still need a separate work-owned trusted store and live OpenShell proof. |
| Canonical finding files are the legacy read surface | `packages/decepticon/decepticon/mcp_server/findings.py`; `runtime/quantum-agent/src/reporting/quality.rs` | Python MCP reads canonical finding Markdown or a legacy graph; the Rust checker validates structure and evidence paths. Neither proves an independent verifier receipt for a desktop work. |

Two independent design candidates and a cross-review are preserved under
`.audit/chat-engagement-candidate-a.md`, `.audit/chat-engagement-candidate-b.md`
and `.audit/chat-engagement-judge.md`. The judge scored the two-thread option
25/30 and the one-thread option 22/30. The proposed design also adopts the
one-thread candidate's separate approval, sandbox and run states.

## Verification and limits

The document's relative links were checked against this worktree, and
`git diff --check` passed. The implementation PRs must supply the local tests,
real OpenShell isolation probes, installed desktop flow and native artifact
measurements listed in the design. Some hosted jobs subsequently reported a
result on PR #1375, but no hosted result substitutes for those product gates.
The trusted-state location was corrected after reviewing the workdir policy.
The current source does not prove that the sandbox shell cannot write the RoE;
the design treats that as an execution blocker until a live negative test passes.
The persistence sketch places the authoritative work list and eventual timeline
in one host-only SQLite database. Work creation, the first message and the
request ID form one transaction. Protected checkpoints and objects remain in
separate per-work directories. The first transaction and work-store migration
now have focused tests on merged main; the complete timeline and concurrent
desktop-client claim remain unproved.
An independent review of this amendment found two missing recovery rules. The
design now keeps a durable `Provisioning` state until the two work directories
exist and pass path checks. It also makes the database approval receipt
authoritative and treats the RoE file as a create-only publication of committed
bytes. A coordinated backup pauses writers and snapshots the database,
checkpoints, protected objects and canonical workspaces together. A second
review caught the missing workspace files. The design now stops owned runs and
sandboxes, compares complete workspace path inventories before and after the
copy, checks file hashes and refuses a changed backup.
These protocols still require crash tests and an actual restore test before
the service can claim durability.
The path publication design uses a host database nonce and a marked temporary
directory for each final path. The rename boundary makes a post-rename path
verifiable on retry; the marker is not execution authority. The Rust
implementation now has focused migration and path-conflict tests, including
Windows no-replace publication. Interrupted publication through the complete
desktop service and restart flow remains a product gate.
An independent review found that ordinary POSIX rename can replace an existing
empty final directory. The design now requires atomic no-replace publication,
parent metadata flush and a conflict test for an empty occupied path.
The optional-instrument amendment defines separate operator choice, grant and
observed runtime state. It does not claim that browser egress, Ghidra,
BloodHound or a native operator view has passed the one-sandbox gate.
The findings amendment chooses the existing revisioned artifact model as the
work result contract. The proposed host registry, publication outbox, verifier
receipt and legacy import are not implemented or tested by this design PR.
PR #1434 verifies only the browser-preview empty state and work switch. A real
finding, evidence read, recovery and cross-work denial remain product gates.

## Current-main reconciliation on 2026-12-17

Current OSS `main` has `WorkId`, a protected SQLite `WorkStore`, atomic
first-message creation, path provisioning, a private loopback work service and
a per-home process lease from merged #1386, #1473, #1476, #1477, #1480 and
#1481. These are locally tested foundation units, not a completed engagement
workflow. Intake, approval, one-sandbox execution, durable result stream,
Tauri host and the rendered Windows desktop journey remain open. In particular,
`clients/desktop` exists in unmerged draft #1365, not in current `main`.

Manul `main` remained `5cc6b036` and SaaS `main` remained `36726ffc` when
rechecked. Their primary local checkouts were behind those remote commits, so
source claims were checked from the remote `main` Git objects. SaaS remote
`main` does contain the seven-step `packages/product-ui` creation form,
wildcard proposal, scope-change confirmation reset and BloodHound run tab
recorded in the linked audit. Manul's `SecurityWorkspace` status, activity and
evidence surface was added to that audit; its `SecurityChat` is a child of the
screen, not the whole engagement UI.
