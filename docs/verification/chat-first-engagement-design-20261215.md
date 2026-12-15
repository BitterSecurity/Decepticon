# Chat-first engagement design review, 2026-12-15

This record covers the [proposed architecture](../design/chat-first-engagement-desktop.md).
It verifies source claims and document consistency. No runtime, desktop app,
OpenShell isolation, or Windows package was tested for this design change.

## Source checks

| Claim | Source checked | Result |
| --- | --- | --- |
| Go marks a work started before the TUI/desktop handoff | `clients/launcher/cmd/start.go:505`; `clients/launcher/internal/engagement/lifecycle.go` | The marker is `plan/.started`; moving its write is required for an unscoped interview. |
| Go and Rust accept different RoE documents | `clients/launcher/internal/engagement/direct_scope.go`; `runtime/quantum-agent/src/operator_api.rs` | Go writes `engagement_name` plus `machine_enforcement`; Rust validation requires additional dates, engagement type, testing window and authorization reference. |
| Purpose and workflow pins are thread-bound | `docs/design/engagement-session-contract.md`; `docs/design/extension-contract.md`; `runtime/quantum-agent/src/bin/server.rs` | Separate intake and execution threads fit the existing contract; one desktop timeline needs an explicit projection. |
| Public web uses a second sandbox | `runtime/quantum-agent/src/sandbox/public_web.rs`; `docs/adr/0020-public-web-openshell-boundary.md` | The current `dcptw-*` path conflicts with one sandbox per work. Its separate egress boundary cannot be removed without a live replacement proof. |
| Sandbox binding uses workspace and approval inputs | `runtime/quantum-agent/src/sandbox/roe.rs`; `runtime/quantum-agent/src/sandbox/provision.rs` | A stable canonical workspace is part of sandbox identity; a desktop-private work copy would change that identity. |

Two independent design candidates and a cross-review are preserved under
`.audit/chat-engagement-candidate-a.md`, `.audit/chat-engagement-candidate-b.md`
and `.audit/chat-engagement-judge.md`. The judge scored the two-thread option
25/30 and the one-thread option 22/30. The proposed design also adopts the
one-thread candidate's separate approval, sandbox and run states.

## Verification and limits

The document's relative links were checked against this worktree, and
`git diff --check` passed. The implementation PRs must supply the local tests,
real OpenShell isolation probes, installed desktop flow and native artifact
measurements listed in the design. Hosted GitHub Actions are unavailable under
the account's billing limit; no hosted result is claimed.
