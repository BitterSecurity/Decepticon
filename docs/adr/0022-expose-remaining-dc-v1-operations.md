# 0022. Expose remaining /dc/v1 operations on the Quantum preview

- **Status:** Proposed
- **Date:** 2026-12-25
- **Related:** [0021-expose-dc-v1-beside-compatible-api.md](0021-expose-dc-v1-beside-compatible-api.md), [dc-v1-server.md](../architecture/dc-v1-server.md), [dc-v1-contract.md](../architecture/dc-v1-contract.md), [QUALITY_BAR.md](../QUALITY_BAR.md)

## Context

ADR-0021 opened a first `/dc/v1` read surface on the Quantum preview
and left prepare, start, message, cancel, and live `Last-Event-ID` to a
later A2 stage. QUALITY_BAR still keeps new public API surface at zero
unless an ADR and plugin-contract review lift that cap.

Current CLI, TUI, MCP, and desktop clients already perform those
operations on the LangGraph-compatible `/threads` and `/runs` routes.
The migration goal requires every current behavior to remain available
after the Rust and Quantum switch. This stage must not drop or stub
those compatible routes, and it must not switch the default runtime.

## Decision

The Quantum preview `/dc/v1` surface adds prepare, start, message,
cancel, and live `Last-Event-ID` beside the existing compatible API.
The handlers call the same process loopback thread and run routes, so
Attempt execution stays on the Quantum runtime. `GET /dc/v1` keeps
`default_path: false`.

The default Compose path does not gain these routes. Plugin contracts
under `packages/decepticon-core` stay unchanged. Clients keep calling
the compatible API until a later adapter stage.

## Consequences

- **Easier:** later clients can prepare, run, observe, message, and
  cancel through first-party names without replacing `/threads` or
  `/runs`.
- **Harder:** `/dc/v1` write and stream routes need the same identity
  fail-closed review as the compatible thread API.
- **Given up:** this stage does not switch the default runtime, rewrite
  clients, remount RoE, or close desktop event parity.
- **Migration:** none. Existing installs keep the current default path
  and the compatible client routes.

## Alternatives considered

- **Rewrite CLI, TUI, MCP, and desktop onto `/dc/v1` in this stage:**
  rejected because the contract keeps clients on the compatible API
  until a later adapter stage.
- **Stub Attempt execution on `/dc/v1`:** rejected because current
  start, message, and cancel behavior must remain real Quantum runs.
- **Switch the default Compose path in the same PR:** rejected because
  A5 owns the default-runtime switch.
