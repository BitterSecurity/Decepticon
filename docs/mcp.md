# MCP tool servers (opt-in)

Decepticon can attach to external **Model Context Protocol** (MCP)
servers — e.g. a Kali MCP daemon or HexStrike — and expose their
tools to the agents alongside the built-in ones.

The integration is **opt-in** and **additive**: nothing is loaded
unless you both (a) install the optional adapter package and (b)
point Decepticon at one or more MCP servers via an env var.

## 1. Install the adapter

```bash
pip install langchain-mcp-adapters
```

The dependency is intentionally **not** in `decepticon`'s base
install — operators who don't use MCP don't pay for it. If the
package is missing when MCP is configured, Decepticon logs a single
warning and continues with built-in tools only.

## 2. Declare your servers

Set `DECEPTICON_MCP__SERVERS` to a JSON object mapping a server name
to a per-server config:

```bash
export DECEPTICON_MCP__SERVERS='{
  "kali": {"url": "http://localhost:8000/mcp", "transport": "streamable_http"},
  "hex":  {"command": "uvx", "args": ["hexstrike"], "transport": "stdio"}
}'
```

Per-server fields:

| Field       | Required for             | Notes                                   |
|-------------|--------------------------|-----------------------------------------|
| `transport` | always (default inferred) | `streamable_http`, `sse`, or `stdio`   |
| `url`       | HTTP transports          | server endpoint                         |
| `command`   | `stdio`                  | executable to launch                    |
| `args`      | `stdio` (optional)       | list of CLI args                        |
| `headers`   | HTTP (optional)          | extra headers, e.g. `Authorization`     |

Malformed JSON, unknown transports, or unreachable servers are
**logged and skipped** — they never crash the agent process.

## 3. Automatic wiring into agent graphs (opt-in, fail-closed)

Auto-wiring is **off by default** (ADR-0021). Setting
`DECEPTICON_MCP__SERVERS` alone enables only the programmatic loader (§4);
no tools are bound into any graph until the operator also sets
`DECEPTICON_MCP__AUTOWIRE=1`.

With the flag set, a server's tools bind only when **all** fail-closed
conditions hold:

- the server lists the agent's role in its `roles` allowlist (no `roles`
  = bind nothing; Soundwave, the orchestrator, `finding_reporter`, and
  verifier roles never receive auto-loaded tools even if listed);
- the tool is named in the server's `allowed_tools` allowlist (no
  `allowed_tools` = bind nothing);
- the server does not use the `stdio` transport (rejected: it would run
  arbitrary executables as control-plane subprocesses outside the sandbox);
- the bare tool name is not safety-critical (`ask_user_question`,
  `complete_engagement_planning` are rejected in every role).

Bound tools are namespaced `<server>__<tool>`. Example:

```json
{
  "kali": {
    "url": "http://localhost:8000/mcp",
    "transport": "streamable_http",
    "roles": ["recon", "exploit"],
    "allowed_tools": ["scan"]
  }
}
```

- A tool whose namespaced name matches a built-in or plugin tool is
  skipped; the built-in tool wins.
- Policy-backed builds (an active host integration policy) never receive
  auto-loaded MCP tools; external tools there must be approved and supplied
  by the host via `policy_tools(role)` (caller-explicit `extra_tools` still
  append as usual).
- An unreachable server is logged and skipped; other servers' tools stay
  available and agent startup still succeeds.

**Security:** MCP tool calls execute outside the per-run sandbox and
bypass the OpenShell policy unless a host policy routes them through
`host.mcp_call` (see `tools/mcp/registry.py` for the discovery/`call_mcp`
path, which remains separate from this static binding). The runtime RoE
middleware is a pass-through for network scope — scope enforcement for
sandboxed bash comes from the OpenShell policy, which MCP calls never
cross. Only allowlist servers whose tools are safe for the intended
engagement scope.

Library callers can pass tools explicitly instead:

```python
from decepticon.agents.build import build_tools

tools = build_tools(
    role="recon",
    standard_tools=my_tools,
    extra_tools=[my_mcp_tool],
)
```

## 4. Programmatic use

```python
from decepticon.tools.mcp import load_mcp_tools, mcp_servers_configured

if mcp_servers_configured():
    tools = await load_mcp_tools()
```
