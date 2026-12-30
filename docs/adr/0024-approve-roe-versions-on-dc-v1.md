# 0024. Approve RoE versions on /dc/v1 with a separate credential

- **Status:** Proposed
- **Date:** 2026-12-30
- **Related:** #2202, #2115, #2140, [0021](0021-expose-dc-v1-beside-compatible-api.md), [0022](0022-expose-remaining-dc-v1-operations.md), [dc-v1-server.md](../architecture/dc-v1-server.md)

## Context

Each client records RoE approval differently. The desktop uses the
`work_server` SQLite store, and the launcher treats an entered target as
approval. `/dc/v1` has no RoE resource, so clients cannot share one approval.

MCP, the TUI and the launcher send the same API token. The server therefore
cannot tell an operator's approval from a request made for an agent.

QUALITY_BAR keeps new public API surface at zero unless an ADR lifts that cap.

## Decision

`/dc/v1` stores RoE documents as numbered versions of an engagement and
workspace. Versions and approvals are append-only rows in the Quantum
PostgreSQL database. Any API client may propose a version.

Approval needs the API token and a second approval token, sent as
`x-decepticon-approval-token`. The server receives only the SHA-256 of that
token, in `DECEPTICON_ROE_APPROVAL_TOKEN_SHA256`. It refuses approval when the
value is unset, and refuses to start when it matches the API token.

An approval names the document hash, the compiled sandbox policy hash and an
operator action ID. Only the latest version can be approved, and not while the
engagement is running.

Once an engagement has a proposed version, `/dc/v1` starts and messages for
execution roles require an approved version whose exact bytes are in
`plan/roe.json`. Engagements without a proposed version are unchanged.

## Consequences

- **Easier:** clients can show and approve the same RoE, and an approval can be
  traced to exact bytes and a policy.
- **Harder:** the approval token must never reach MCP, agent or sandbox
  processes. Clients that approve must publish the approved document.
- **Given up:** approving a scope change during a run. #2202 step 4 adds it.
- **Migration:** none. Without the new setting, approval is refused and
  existing engagements behave as before.

This does not close #2115. The LangGraph-compatible run routes are not gated,
and the sandbox can still rewrite `plan/roe.json` after a start. The sandbox
admission check must compare with the approved version to close that gap.

## Alternatives considered

- **Quantum's key-value store:** rejected because `/store/items` accepts writes
  from any API token holder, so an agent could record its own approval.
- **Files under the trusted state root:** rejected because the server mounts
  that directory read-only.
- **Giving the server the approval token itself:** rejected because the server
  only needs to verify it.
