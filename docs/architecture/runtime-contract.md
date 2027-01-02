# A2 runtime contract

Status: first A2 unit. Grounding revision
`141315b8ebf6723ca9b10aab1224d9182064b785`. This document records the
LangGraph-compatible API that clients keep on port 2024. It is a design-stage
record, not an installation guide. The published v3.0.0 Compose stack now
starts Quantum on that port; see [runtime architecture](../architecture.md).

The migration design names this stage
[A2 Runtime contract](rust-quantum-migration-design.md): first close the
default-path switch behind a LangGraph-compatible API, then move in stages
to a first-party contract (`/dc/v1`: Engagement > Session > Attempt >
Event). The [A1 system map](system-map.md) inventories owners and entry
points. The [engagement session contract](../design/engagement-session-contract.md)
already maps Session and Attempt onto LangGraph thread and run IDs. This
record freezes the HTTP, stream, identity, and operator surface that CLI,
TUI, MCP, and the launcher already call on port 2024.

This unit is source investigation of the current callers. It does not
claim a new live default-path run, a Quantum preview replay, or that
every listed Quantum gap is closed.

## Switch rule

The published v3.0.0 Compose stack uses
`ghcr.io/bittersecurity/decepticon-quantum-agent:3.0.0` and runs
`decepticon-quantum-server` on port 2024. This new-install cutover does not
qualify existing v2 checkpoint migration or full feature parity.

Source Compose already starts `decepticon-quantum-server` on that client
port. Clients keep this same LangGraph-compatible API. Client rewrites wait
for the later `/dc/v1` stages.

The Quantum server already speaks a LangGraph SDK HTTP contract on
`:2024`. `GET /dc/v1` still reports `default_path: false`. Known
compatibility gaps below stay open until a merged obligation PR verifies
the remaining Rust path.

## Identity

Keep the identities in the engagement session contract. A later `/dc/v1`
rename does not change the authority rules.

| Logical field | Current representation | Later `/dc/v1` name |
|---|---|---|
| Engagement | `engagement_name` slug | Engagement |
| Workspace | trusted `workspace_path` | same workspace binding |
| Session | `thread_id` | Session |
| Attempt | `run_id` | Attempt |
| Event | SSE event id and transcript `after_index` | Event |
| Role | `assistantId` / `assistant_id` | same registered role |
| Workflow | persisted workflow pin ID, version, SHA | same pin |
| Scope | workspace `plan/roe.json` | same RoE digest |

New CLI, TUI, and MCP threads carry `engagement_name`, `workspace_path`,
and `assistantId` on create. Saving those fields only after create can
leave an unbound thread. A CLI thread ID is not a desktop Work ID.

Two observation cursors stay distinct:

- Persisted transcript pagination uses `after_index` and `next_index`.
- Live SSE recovery uses the server event ID / `Last-Event-ID` on the
  same thread and run.

Attach and observe do not create a duplicate run. Cancel of "no active
run" is an ordinary result. Cancel and detach do not delete conversation
state, workspace files, credentials, or volumes.

## LangGraph-compatible HTTP surface

Published v3 Quantum and the earlier v2.2.2 Python LangGraph server both
listen on port 2024. Callers below are the current product sources, not a
generated OpenAPI dump.

### Health and catalog

| Method and path | Callers | Required for the switch |
|---|---|---|
| `GET /ok` | launcher health, CLI readiness, TUI service status, Compose healthcheck | required |
| `POST /assistants/search` | launcher health and CLI readiness (`graph_id=decepticon`), TUI `/agent`, MCP graph listing | required |

Launcher and Compose treat `/ok` as process health. Graph readiness is
`/assistants/search` returning the `decepticon` assistant.

### Threads and runs

| SDK operation | HTTP | Callers |
|---|---|---|
| `assistants.search` | `POST /assistants/search` | TUI, launcher, MCP |
| `threads.create` | `POST /threads` | TUI, MCP, headless `scan`, engagement schedule |
| `threads.search` | `POST /threads/search` | TUI, launcher transcript/cancel, MCP, time-window resume, Quantum local CLI |
| `threads.get` | `GET /threads/{id}` | TUI thread store, Quantum local CLI, legacy checkpoint audit |
| `threads.update` | `PATCH /threads/{id}` | TUI thread metadata |
| `threads.getState` / `threads.get_state` | `GET /threads/{id}/state` | TUI, launcher transcript, MCP |
| `runs.create` | `POST /threads/{id}/runs` | MCP start/send, time-window resume, native browser run |
| `runs.list` | `GET /threads/{id}/runs` | launcher cancel/transcript, MCP latest run |
| `runs.get` | `GET /threads/{id}/runs/{run_id}` | native browser run, legacy checkpoint audit |
| `runs.stream` | `POST /threads/{id}/runs/stream` | TUI submit/resume, headless `scan` |
| `runs.joinStream` / `runs.join_stream` | `GET /threads/{id}/runs/{run_id}/stream` | TUI reconnect, MCP watch |
| `runs.join` | join the same run stream | native browser run |
| `runs.cancel` | `POST /threads/{id}/runs/{run_id}/cancel` | TUI, launcher cancel, MCP cancel, native browser run |

Stream recovery on the TUI posts `/threads/{id}/runs/stream`, then
reconnects with `GET /threads/{id}/runs/{run_id}/stream?cancel_on_disconnect=0`
and `Last-Event-ID`. A lost cursor is not permission to rerun the original
POST.

Benchmark and some Quantum preview checks also use stateless
`POST /runs/stream` and `POST /runs/wait`. Those routes stay on the
compatible server even though the default TUI uses the threaded stream.

### Stream modes and events

TUI `STREAM_OPTIONS` requests `values`, `messages`, `updates`, and
`custom`, with subgraph streaming and resumable streams. MCP watch uses
`custom`, `updates`, and `messages`.

The TUI handles these SSE event names:

| Event | Use |
|---|---|
| `metadata` | capture `run_id` for interrupt and cancel |
| `error` | surface a server or model failure |
| `custom` | sub-agent and runtime custom events |
| `updates` | interrupt payloads, including `ask_user_question` |
| `messages` | live token snapshots |
| `values` | committed state, including the messages array |

Run status values the clients already distinguish: `pending`, `running`,
`interrupted`, `completed`, `error`. Transport disconnect is not a
terminal agent outcome. An interrupted question stays paused.

## Operator routes on the same process

These routes are not part of the stock LangGraph `/threads`,
`/assistants`, `/runs` surface. They still live on the agent-server
process because the TUI, MCP, and local CLI call them there.

### Python path

| Method and path | Callers |
|---|---|
| `GET /_decepticon/bundles` | TUI `/plugins`, TUI session doctor, MCP plugin tools |
| `POST /_decepticon/bundles/{name}/enable` | TUI `/plugins enable`, MCP plugin enable |
| `POST /_decepticon/bundles/{name}/disable` | TUI `/plugins disable`, MCP plugin disable |
| `POST /_decepticon/roe/validate` | TUI RoE validation |
| `GET /_decepticon/roles/{role}/purpose` | TUI role purpose |

Python `GET /_decepticon/bundles` returns `resolution` (`source`,
`value`, `enabled`) from `explain_enabled_bundles()`. Runtime bundle
toggle is part of the default contract.

### Quantum path

The published v3.0.0 Compose stack starts this Quantum server. The earlier
v2.2.2 release used the Python path above.

| Method and path | Quantum state |
|---|---|
| `GET /_decepticon/local/protocol` | Quantum local CLI |
| `GET /_decepticon/roles/{role}/purpose` | present |
| `GET /_decepticon/bundles` | inventory present; `toggle_supported` is false |
| `POST /_decepticon/roe/validate` | present |
| `POST /_decepticon/roe/preflight` | Quantum only |

## Desktop preview is a separate contract today

The desktop preview talks to `work_server`, not to the default
LangGraph-compatible port. Work routes live under `/v1/works` and
related intake, RoE, and execution-intent paths:

- `GET /v1/intake-status`
- `POST /v1/works`, `GET /v1/works`
- `GET /v1/works/{id}`
- `GET /v1/works/{id}/first-message`
- `GET /v1/works/{id}/draft`, `PUT /v1/works/{id}/draft`
- `POST /v1/works/{id}/intake-turns`, `GET /v1/works/{id}/intake-turns`
- `POST /v1/works/{id}/provision`
- `POST /v1/works/{id}/roe-candidates`
- `GET /v1/works/{id}/roe-candidates/latest`
- `POST /v1/works/{id}/roe-approval`, `GET /v1/works/{id}/roe-approval`
- `POST /v1/works/{id}/execution-intents`
- `GET /v1/works/{id}/execution-intents/current`
- `POST /v1/works/{work}/execution-intents/{intent}/admission`
- `GET /v1/works/{work}/execution-intents/{intent}/admission`
- `POST /v1/works/{work}/execution-intents/{intent}/runtime`
- `GET /v1/works/{work}/execution-intents/{intent}/runtime`
- `POST /v1/works/{work}/execution-intents/{intent}/quantum-invocations`
- `GET /v1/works/{work}/execution-intents/{intent}/quantum-run`

Desktop execution-record events carry the same content as the TUI:
messages, tool calls, questions, budget, and status. That Work readback
is recorded in [desktop-event-parity.md](desktop-event-parity.md). This
unit records the LangGraph-compatible obligation. It does not join Work
IDs to thread IDs and does not add `/dc/v1`.

## Known compatibility gaps

These gaps were recorded at this A2 grounding revision and require fresh
qualification before claiming full v2 parity. They
stay on the obligation list until a merged PR verifies the remaining
Rust path.

- Quantum `GET /_decepticon/bundles` omits Python `resolution` fields.
  Open PR 1836 claims that field set; this contract does not close it.
- Quantum bundle toggle is unsupported. Source Compose TUI and MCP
  enable and disable fail closed while `toggle_supported` is false.
  The earlier v2.2.2 release used the Python toggle path.
- Plugin graphs remain incomplete on the Quantum server relative to
  the Python catalog. Quantum registers AutoBot graph
  `autobot` only when `DECEPTICON_ENABLE_BLUE=1` and
  `DECEPTICON_BLUE_MODEL` or `AUTOBOT_MODEL` is set. That registration
  does not claim a Blue model turn.
- Desktop Work identity is still separate from CLI thread identity.
- Source Compose Quantum serves `/dc/v1` beside the compatible API.
  `GET /dc/v1` still reports `default_path: false`. The Quantum
  `/dc/v1` server stages are [dc-v1-server.md](dc-v1-server.md).
  The earlier v2.2.2 Python LangGraph server did not serve `/dc/v1`.

Open behavior obligations remain in
[rust-port-obligations.md](../design/rust-port-obligations.md). This
contract does not close them.

## Later A2 stages

After this LangGraph-compatible freeze, later A2 units may introduce
`/dc/v1` in stages and align desktop execution-record events with the
TUI. The first `/dc/v1` resource contract is
[dc-v1-contract.md](dc-v1-contract.md). The Quantum `/dc/v1`
server stages are [dc-v1-server.md](dc-v1-server.md). Desktop Work
execution-record parity is
[desktop-event-parity.md](desktop-event-parity.md). This freeze still
does not add a default-path `/dc/v1` server. `GET /dc/v1` still
reports `default_path: false`.

## What this unit does not do

- No client rewrite in this unit.
- No `/dc/v1` server, schema, or client adapter.
- No A3 graph, tool, or middleware port.
- No A4 migrate-on-consent implementation.
- No CHANGELOG edit.
- No claim that hosted CI ran.
