# ADR-0021: Opt-in, fail-closed auto-wiring of external MCP tools

- **Status:** Proposed
- **Date:** 2026-12-25
- **Deciders:** ATLAS-DEV78423 (proposed)
- **Related:** #1774 (implementation), ADR-0013/ADR-0014 (Decepticon as an MCP *server* — distinct from this client-side import), `tools/mcp/registry.py` (on-demand discovery via `call_mcp`)

## Context

Issue #1774 wires externally supplied MCP client tools into agent graphs.
The runtime's only enforced network-scope boundary is the OpenShell
sandbox policy (`middleware/roe.py` is a pass-through); MCP calls made
from the LangGraph control plane never cross that policy. Binding every
tool from every `DECEPTICON_MCP__SERVERS` entry into every non-Soundwave
role would therefore silently widen the scope boundary whenever an
operator merely enabled the loader. There is a second, pre-existing MCP
client surface — `tools/mcp/registry.py` — which discovers servers from
`~/.decepticon/mcp-servers.json` on demand (`list_mcps`/`search_mcp_tools`/
`call_mcp`) and, under a host policy, proxies calls through
`host.mcp_call` with per-server `allowed_tools` checks. Static graph
binding from environment configuration is a different shape (tools must
exist at graph construction) and needs its own gate rather than a
duplicate uncontrolled path.

## Decision

Auto-wiring stays a separate, opt-in mechanism with fail-closed rules:
`DECEPTICON_MCP__AUTOWIRE=1` is required in addition to
`DECEPTICON_MCP__SERVERS`; each server binds only the roles in its
`roles` allowlist and only the tools in its `allowed_tools` allowlist
(empty allowlist binds nothing); orchestrator/verifier/reporter/Soundwave
roles never receive auto-loaded tools; stdio servers are rejected;
safety-critical bare names are rejected; bound tools are namespaced
`<server>__<tool>`. Policy-backed builds never auto-wire — host-approved
tools arrive via `policy_tools(role)`, and proxied calls via
`host.mcp_call` remain the registry path's responsibility.

## Consequences

- **Easier:** operators get static MCP tool binding for specialist roles
  without trusting arbitrary servers; the scope boundary is explicit in
  configuration and logs name every wired tool at build time.
- **Harder:** deployments must write per-server allowlists; there is no
  call-time RoE adapter for MCP tools (their argument shapes vary per
  server), so the allowlist + namespacing is the control.
- **Given up:** zero-config auto-wiring from `DECEPTICON_MCP__SERVERS`
  alone, and stdio MCP servers in agent graphs.
- **Migration:** existing `DECEPTICON_MCP__SERVERS` deployments keep
  programmatic loading (§4 of docs/mcp.md); auto-wiring requires adding
  the flag plus `roles`/`allowed_tools` per server.

## Alternatives considered

- **Warning-only auto-wiring (previous revision of #1774):** rejected —
  a log line does not change the scope boundary.
- **Route all auto-loaded calls through `tools/mcp/registry.py`:** the
  registry is an on-demand discovery/call surface, not a static graph
  binding; reusing its per-server `allowed_tools` check shape (mirrored
  here) without changing its runtime model is the proportionate reuse.
- **Call-time RoE argument inspection:** rejected as fragile — MCP tool
  argument schemas are server-defined, so target extraction cannot be
  done reliably generically.
