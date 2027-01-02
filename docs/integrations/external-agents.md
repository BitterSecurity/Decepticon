# External agents — Claude Code, Codex, OpenClaw & Hermes

Decepticon ships an **engagement MCP server** so external agent runtimes can
discover and observe engagements, launch a background run, send follow-up
messages, inspect state, and cancel runs. The installed CLI also manages
services and local Blue Cell sensors. The v3.0.0 MCP bridge lists plugin
bundles; the Quantum API reports live bundle toggling as unsupported.
Service and sensor lifecycle remain CLI operations.

This makes Decepticon usable from Claude Code, Codex,
[OpenClaw](https://github.com/openclaw/openclaw), and
[Hermes](https://github.com/NousResearch/hermes-agent).

```
Coding agent  ──MCP stdio──▶  decepticon mcp serve  ──container exec──▶  Decepticon server
```

The bridge is a thin control plane. The red-team work runs inside the
agent server on port 2024. The published v3.0.0 Compose stack execs
`decepticon-mcp` in the `langgraph` service, which runs
`decepticon-quantum-server`. The MCP
layer translates tool calls into compatible thread and run requests and reads
persisted transcript/state.
Its findings tool summarizes the canonical `findings/{severity}_{number}_{slug}.md`
artifacts (and legacy `FIND-NNN.md`) from the engagement workspace, and falls back
to the legacy `graph.json` (with full SARIF export) when that file exists. The
engagement-level `report/` synthesis is not exposed.

## Tools

| Tool | Purpose |
|------|---------|
| `decepticon_list_graphs` | Discover engagement graphs (decepticon, recon, soundwave, …) |
| `decepticon_list_engagements` | Browse / resume recent engagements |
| `decepticon_start_engagement` | Launch a background engagement (targets + scope/RoE) |
| `decepticon_send_message` | Queue a follow-up turn or `/model` change after the active run |
| `decepticon_transcript` | Read the orchestrator narrative incrementally (watch) |
| `decepticon_watch` | Tail the live sub-agent stream for a few seconds |
| `decepticon_engagement_state` | Inspect OPPLAN / objectives / scope / phase |
| `decepticon_engagement_status` | Latest run status + whether findings exist (canonical `findings/*.md` or legacy `graph.json`) |
| `decepticon_engagement_findings` | Findings summary: canonical `findings/*.md` counts, or `graph.json` summary / SARIF when that file is visible |
| `decepticon_cancel_engagement` | Stop the active run |
| `decepticon_blue_status` | Read receiver and monitor metrics |
| `decepticon_blue_sources` / `decepticon_blue_events` | Read delivered sources and cursor-based target events |
| `decepticon_blue_incidents` / `decepticon_blue_notifications` | Read monitor incidents and defensive messages |
| `decepticon_blue_body` | Read a bounded captured request-body preview |
| `decepticon_blue_search` / `decepticon_blue_timeline` | Correlate target events by exact ID/source or time window |
| `decepticon_plugin_bundles` | List live plugin bundle state |
| `decepticon_plugin_enable` / `decepticon_plugin_disable` | Listed for protocol compatibility; v3 Quantum reports live toggling unsupported |

Run-control tools use the `thread_id` returned by `decepticon_start_engagement`
or listed by `decepticon_list_engagements`. Findings tools use an
`engagement_name`. The MCP bridge resolves active run IDs internally. Blue
reads require a running local sensor and monitor; starting or stopping those
services remains a host CLI operation (`decepticon blue start|stop --file ...`),
outside the MCP bridge. The TUI `/blue up` and `/blue stop` show host
instructions rather than starting or stopping the sensor themselves.

## 1. Claude Code and Codex with the installed CLI

The installed `decepticon` launcher can expose MCP tools through the running
`langgraph` service. Source Compose runs `decepticon-quantum-server` in that
service. The launcher execs `decepticon-mcp` there. This uses the same agent
server as the interactive CLI, with no separate Python installation on the
host. Start the stack with `decepticon start` first. `decepticon mcp serve` is
a stdio server for coding agents; do not run it in an interactive terminal
expecting a prompt.

Register the launcher with either coding agent:

```bash
# Claude Code: user scope makes it available across projects.
claude mcp add --scope user decepticon -- decepticon mcp serve

# Codex: MCP server configuration is shared by the CLI and IDE extension.
codex mcp add decepticon -- decepticon mcp serve
```

The command after `--` must resolve to the installed launcher. If `decepticon`
is not on the coding agent's `PATH`, substitute its absolute path. Check the
registration with `claude mcp get decepticon` or `codex mcp get decepticon`,
then ask the agent to list Decepticon graphs before starting an engagement.
The launcher keeps MCP stdout reserved for JSON-RPC and sends runtime errors
to stderr. A missing install or stopped stack produces an MCP startup error;
run `decepticon onboard` or `decepticon start`, respectively.

Install the [Decepticon Agent Skill](../../skills/decepticon/SKILL.md)
to teach either coding agent how to wrap the installed CLI. MCP is optional;
the skill uses CLI diagnostics, transcript replay, and interactive sessions first.
A released launcher installs the version-matched skill with:

```bash
decepticon skill install
# Or choose one: --client claude | --client codex | --client opencode
# The default (both) keeps installing for Codex and Claude Code.
```

From a source checkout using a development launcher:

```bash
cd clients/launcher
go run . skill install --from ../../skills/decepticon
```

The installer preserves a modified existing skill unless `--force` is given;
`--force` backs it up before replacing it. Restart the coding agent after
registering MCP or installing the skill.

For the installed Docker stack, start an engagement through the interactive
CLI after selecting its workspace. The launcher binds that one engagement at
`/workspace`, so `decepticon_start_engagement` for any other name is refused with
an error naming the bound engagement, and nothing is written. Starting the bound
engagement's own name works: the RoE is written into the bound workspace and the
run is dispatched with it. The MCP tool can also observe the CLI thread through
`decepticon_list_engagements` and `decepticon_transcript`. On a stack whose
`/workspace` mount holds many engagements, `decepticon_start_engagement` creates
`/workspace/<engagement_name>` and runs against it.

## 2. Python package or source checkout

```bash
# Install Decepticon with the MCP server extra
pip install 'decepticon[mcp]'        # or: uv sync --extra mcp

# Start the source Docker stack. See docs/getting-started.md.
# The published v3.0.0 Compose stack runs decepticon-quantum-server on port 2024.

# Smoke-test the bridge over stdio (Ctrl-C to exit):
DECEPTICON_SKIP_BOOT=1 decepticon-mcp --transport stdio
```

> **`DECEPTICON_SKIP_BOOT=1`** — always set this for the bridge. The launcher
> sets it when it execs `decepticon-mcp` in the `langgraph` service. The bridge
> talks to the agent server on port 2024 and does not build agents in-process.
> RoE is enforced inside that server, not in this process.

The bridge connects to `DECEPTICON_API_URL` (default `http://localhost:2024`).
Override with `--langgraph-url` or the env var. For the local Quantum server,
pass its `DECEPTICON_QUANTUM_API_TOKEN`; the bridge sends it as `x-api-key` only
to a loopback origin or the Compose `langgraph:2024` service. If you point the
bridge or CLI at a remote API, set `DECEPTICON_QUANTUM_REMOTE_API_TOKEN`
explicitly for that server. The local installation token and Compose's
`LANGGRAPH_API_KEY` alias are not sent to remote URLs by the Rust bridge,
current TypeScript CLI or Python CLI/MCP clients. Those authenticated clients
do not follow HTTP redirects, so configure the final API URL directly.

## 3. OpenClaw

```bash
# Register the engagement MCP server (stdio)
openclaw mcp set decepticon '{
  "command": "decepticon-mcp",
  "args": ["--transport", "stdio"],
  "env": { "DECEPTICON_API_URL": "http://localhost:2024", "DECEPTICON_SKIP_BOOT": "1" }
}'

# Install the agent skill (clone the repo first, then point at the skill dir)
openclaw skills install ./Decepticon/skills/decepticon --as decepticon --global
openclaw gateway restart
```

Now message your OpenClaw agent (dashboard or any connected channel, e.g.
Telegram for phone): *"Start a Decepticon recon engagement against
`https://test.example.com` — scope only that host — then watch it and summarise
findings."* The agent calls `decepticon_start_engagement`, polls
`decepticon_transcript`, and reports findings.

## 4. Hermes

```yaml
# ~/.hermes/config.yaml
mcp_servers:
  decepticon:
    command: decepticon-mcp
    args: ["--transport", "stdio"]
    env:
      DECEPTICON_API_URL: "http://localhost:2024"
      DECEPTICON_SKIP_BOOT: "1"
```

```bash
# Install the skill for Hermes (copy the skill folder into Hermes' skills dir)
cp -r ./Decepticon/skills/decepticon ~/.hermes/skills/red-teaming/decepticon
```

Restart Hermes; the `decepticon` skill and `decepticon_*` tools become available.

### The bundled skill

The conventional `skills/<name>/SKILL.md` path makes the CLI wrapper
discoverable by skill tooling. Runtime knowledge used inside Decepticon lives
separately under `packages/decepticon/decepticon/skills/`. Source Quantum
reads that tree in process through `DecepticonSkillsMiddleware`. The Python
package path can index the same tree with Skillogy. It is not installed into
the host coding agent by this command.

The skill at `skills/decepticon/` is one canonical AgentSkill
that loads in **both** OpenClaw and Hermes (same `SKILL.md` format), using
progressive disclosure so the always-loaded context stays lean:

- `SKILL.md` — CLI entry point, installation checks, terminal interaction,
  scope, and result interpretation.
- `reference.md` — optional MCP parameters, cursors, and return schemas.
- `examples.md` — CLI diagnosis, engagement startup/resume/cancel, Blue Cell,
  and artifact inspection.

Both install commands above copy the whole directory, so the reference files
come along automatically. OpenClaw installs it globally as `decepticon`; Hermes
auto-discovers it under the `red-teaming` category.

## 5. Optional MCP workflow

1. `decepticon_start_engagement(targets=[...], instruction="In scope: …; Out of scope: …")`
   → keep the `thread_id`.
2. `decepticon_transcript(thread_id, after_index=…)` — poll to narrate progress
   (operator prompts, coordinator replies, `task()` delegations to specialists).
   `decepticon_watch(thread_id)` tails the live sub-agent feed for a few seconds.
3. `decepticon_send_message(thread_id, "focus on the API, skip the marketing site")`
   — steer mid-engagement, answer the coordinator, or `/model anthropic/claude-opus-4-8`.
4. `decepticon_engagement_state(thread_id)` — check the OPPLAN / phase.
5. `decepticon_engagement_findings(engagement_name, include_sarif=true)` — read
   `graph.json` when present. Check the selected host workspace's
   `findings/FIND-*.md` and `report/` files for canonical results.
6. Later, `decepticon_list_engagements()` to resume any thread by `thread_id`.

## 6. Remote / networked use (optional)

The bridge can launch authorized engagements, so the `streamable-http`
transport **refuses to bind a non-loopback `--host` without authentication** —
a bare `--host 0.0.0.0` exits with an error unless one of the modes below is
configured. Auth is enforced by the MCP SDK's bearer backend (a missing or
invalid `Authorization: Bearer` token gets a 401 before any tool runs).

**Shared-secret (OSS / single operator).** The token is read only from the
environment, never from argv:

```bash
DECEPTICON_MCP_TOKEN=$(openssl rand -hex 32) \
DECEPTICON_SKIP_BOOT=1 decepticon-mcp --transport streamable-http \
  --host 0.0.0.0 --port 8765 --langgraph-url http://decepticon-host:2024
```

Clients send `Authorization: Bearer <token>`.

**JWT (OAuth 2.1 resource server — multi-tenant / shared deployments).** Validates the
bearer JWT's signature, `iss`, and `aud` against your identity provider's JWKS
(or a static public key via `--auth-public-key`). This is the posture the MCP
June-2025 spec prescribes for remote servers:

```bash
DECEPTICON_SKIP_BOOT=1 decepticon-mcp --transport streamable-http \
  --host 0.0.0.0 --port 8765 --langgraph-url http://decepticon-host:2024 \
  --issuer https://issuer.example.com --audience decepticon-mcp \
  --jwks-uri https://issuer.example.com/.well-known/jwks.json \
  --required-scope engage
```

Point the agent's MCP client at `http://<bridge-host>:8765/mcp`. Loopback
(`--host 127.0.0.1`) stays auth-free for local stdio-equivalent use.

## Authorization

Engagements run under Decepticon's Rules-of-Engagement enforcement. The calling
agent **must** pass scope (in / out of scope) in the `instruction` argument and
only target assets the operator is authorized to test. See the bundled
`skills/decepticon/SKILL.md` for the agent-facing contract.
