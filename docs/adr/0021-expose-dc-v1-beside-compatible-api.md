# 0021. Expose /dc/v1 beside the LangGraph-compatible API

- **Status:** Proposed
- **Date:** 2026-12-25
- **Related:** [dc-v1-contract.md](../architecture/dc-v1-contract.md), [runtime-contract.md](../architecture/runtime-contract.md), [QUALITY_BAR.md](../QUALITY_BAR.md)

## Context

A2 first froze the LangGraph-compatible surface, then recorded the
`/dc/v1` resource names. The next A2 stage is a first runtime for those
names. QUALITY_BAR keeps new public API surface at zero unless an ADR
and plugin-contract review lift that cap.

The default product path remains the Python LangGraph image on port
2024. Clients are not rewritten in this stage. The Quantum preview
already serves the compatible API on the same client port when selected.

## Decision

The Quantum preview server exposes a first `/dc/v1` HTTP surface beside
the existing LangGraph-compatible routes. This stage serves discovery,
engagement listing, scoped session attach, and transcript observe by
`after_index`. Prepare, start, message, cancel, and live `Last-Event-ID`
stay on later A2 stages.

The default Compose path does not gain these routes. Plugin contracts
under `packages/decepticon-core` stay unchanged. Clients keep calling
the compatible API until a later adapter stage.

## Consequences

- **Easier:** later clients can read Engagement, Session, and Event
  names without replacing `/threads` or `/runs`.
- **Harder:** `/dc/v1` now needs the same identity fail-closed review as
  the compatible thread API.
- **Given up:** this stage does not switch the default runtime, rewrite
  clients, or join desktop Work IDs to CLI thread IDs.
- **Migration:** none. Existing installs keep the current default path.

## Alternatives considered

- **Add `/dc/v1` to the default Python image:** rejected because A2
  stages the first-party contract on the Quantum preview while the
  default path stays compatible.
- **Rewrite CLI, TUI, and MCP onto `/dc/v1` in the same stage:**
  rejected because the contract keeps clients on the compatible API
  until a later stage.
- **Ship every contract operation at once:** rejected to keep the first
  runtime slice within the QUALITY_BAR line budget.
