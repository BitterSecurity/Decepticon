# `/dc/v1` runtime contract

Status: first `/dc/v1` stage of A2. Grounding revision
`84cef2d2a45be85e32483773c307fc611983fcb9`. This document specifies the
first-party resource contract named by the migration design. It does not
add a `/dc/v1` server, client adapter, or default-runtime switch.

The design names this stage
[A2 Runtime contract](rust-quantum-migration-design.md): after the
LangGraph-compatible freeze, move in stages to `/dc/v1` with the
hierarchy Engagement > Session > Attempt > Event. The
[A2 runtime contract](runtime-contract.md) records the current
LangGraph-compatible HTTP surface. The
[engagement session contract](../design/engagement-session-contract.md)
already defines authority, operations, and the two observation cursors.
This stage names the first-party resources those mappings will use.

This unit is a specification. It does not claim a live `/dc/v1` run.

## Stage rule

`/dc/v1` is introduced in stages. This stage freezes names, identities,
operations, event content, and error rules. The Quantum preview server
stages are [dc-v1-server.md](dc-v1-server.md). Clients keep the LangGraph-compatible
API on port 2024 until a later adapter stage lands and the A5 switch
gate allows a default-path change.

No new public HTTP route is added here. A later route change needs the
repository ADR and plugin-contract review required for a new public API
surface.

## Resource hierarchy

| Resource | Meaning | Current representation |
|---|---|---|
| Engagement | One authorized piece of work, shared by CLI, TUI, MCP, and desktop | `engagement_name` slug; desktop still uses a separate Work ID |
| Session | One conversation bound to an Engagement and workspace | LangGraph `thread_id` |
| Attempt | One execution try on a Session | LangGraph `run_id` |
| Event | One observation on an Attempt | SSE event id, transcript `after_index`, or desktop intake `sequence` |

A display name, arbitrary path, UI mode, tool grant, or workflow choice
cannot supply authority. Workspace binding stays the trusted
`workspace_path`. Scope stays canonical `plan/roe.json`. Role stays the
registered `assistantId` / `assistant_id`. Workflow pins stay the
persisted ID, version, and SHA.

Plan, Red, and Blue keep separate Sessions inside one Engagement. Resume
keeps the selected role and workflow pin.

A CLI thread ID is not a desktop Work ID today. `/dc/v1` Engagement is
the target shared identity. This stage does not join those IDs.

## Identity fields

| `/dc/v1` field | Current field | Authority |
|---|---|---|
| `engagement` | `engagement_name` | Selected installation |
| `workspace` | trusted `workspace_path` | Launcher or authenticated host |
| `session` | `thread_id` | Runtime session metadata and checkpoint |
| `attempt` | `run_id` | Runtime attempt metadata |
| `event` | SSE id / `after_index` / intake `sequence` | Same Session and Attempt |
| `role` | `assistantId` / `assistant_id` | Server role registry |
| `workflow` | workflow pin | Server catalog and checkpoint |
| `scope` | `plan/roe.json` digest | Operator-provisioned RoE |

New CLI, TUI, and MCP Sessions must carry engagement, workspace, and role
on create. Saving those fields only after create can leave an unbound
Session. Unbound Sessions still require explicit adoption. Foreign
checkpoints cannot be adopted.

## Operations

These operations keep the semantics in the engagement session contract.
Preparation is not execution. Attach and observe do not create a
duplicate Attempt or replay the original prompt.

| Operation | Current default-path mapping | `/dc/v1` target |
|---|---|---|
| List engagements | `decepticon engagements`; MCP `decepticon_list_engagements`; scoped thread search | List Engagements |
| Prepare | `decepticon start`; `start --background` | Prepare an Engagement without starting an Attempt |
| Start | MCP `decepticon_start_engagement`; TUI submit | Start an Attempt on a Session |
| Attach | `decepticon attach`; read thread and join active run | Attach to a Session |
| Observe transcript | TUI transcript; MCP `decepticon_transcript(after_index, limit)` | Read committed Events by `after_index` |
| Observe live | TUI SSE; MCP `decepticon_watch`; `Last-Event-ID` | Read live Events by event id |
| Message | TUI submit; MCP `decepticon_send_message` | Append an operator message and start or enqueue an Attempt |
| Cancel | `decepticon cancel`; MCP `decepticon_cancel_engagement` | Cancel the active Attempt |

"No active Attempt" is an ordinary cancel result. Cancel and detach do
not delete conversation state, workspace files, credentials, or volumes.
Stack shutdown remains `decepticon stop`.

## Observation cursors

The two current cursors stay distinct on `/dc/v1`:

- Persisted transcript pagination uses `after_index` and `next_index`.
  It reads committed Events and can be repeated without mutation.
- Live recovery uses the Event id / `Last-Event-ID`, bound to the same
  Session and Attempt. A lost cursor is not permission to rerun the
  original start POST.

Desktop intake currently pages with `after_sequence` on Work turns. That
cursor is not interchangeable with `after_index` or `Last-Event-ID`.

Transport disconnect is not a terminal Attempt outcome. Clients preserve
Session and Attempt IDs across reconnect and show transport status
separately from `pending`, `running`, `interrupted`, `completed`, and
`error`. An interrupted question stays paused.

## Event content

The design requires desktop execution-record events to carry the same
content as the TUI: messages, tool calls, questions, budget, and status.

TUI activity types that `/dc/v1` Events must be able to represent:

- `user`
- `ai_message`
- `tool_result`
- `bash_result`
- `delegate`
- `system`
- `subagent_start`
- `subagent_end`
- `ask_user_question`
- `ask_user_answer`
- `background_complete`

LangGraph-compatible stream events that produce that content remain
`metadata`, `values`, `messages`, `updates`, `custom`, and `error`.
`ask_user_question` may arrive as a custom event or as an `updates`
interrupt payload.

Desktop intake turns expose `user_content`, `assistant_content`, and
`state`. Desktop Work execution-record events that carry tool calls,
questions, budget, and status are recorded in
[desktop-event-parity.md](desktop-event-parity.md). This contract stage
records the required Event content. It does not itself change the
desktop renderer or `work_server`.

Quantum preview execution records already use attempt lifecycle kinds
such as `attempt_claimed`, `attempt_dispatched`, `attempt_completed`,
`attempt_failed`, `attempt_paused`, `attempt_cancelled`, and
`observation`. Those kinds are runtime lifecycle, not a substitute for
TUI message, tool, question, budget, and status content.

## Errors and fail-closed rules

- A missing or foreign Engagement, workspace, Session, or Attempt binding
  is rejected. The client does not guess an identity.
- Red execution without usable machine scope fails closed.
- Cross-purpose workflow pins are rejected.
- An unbound historical Session requires explicit adoption.
- UI disconnect, timeout, or a lost live cursor does not start a new
  Attempt.
- Cancel of a missing active Attempt returns an ordinary empty result.
- RoE validation stays fail-closed on the existing operator route until
  a later `/dc/v1` server stage remounts it.

## Compatibility with the LangGraph-compatible API

Until a later stage implements `/dc/v1`, the default path remains the
LangGraph-compatible surface in
[runtime-contract.md](runtime-contract.md):

- `GET /ok`
- `POST /assistants/search`
- thread and run create, search, state, stream, join, and cancel
- operator routes under `/_decepticon`

The published v3.0.0 Compose stack starts the Quantum server, which serves `/dc/v1`
beside that compatible API. `GET /dc/v1` still reports
`default_path: false`. The earlier v2.2.2 Python LangGraph server did not
serve `/dc/v1`. `/dc/v1` names do not replace those
routes in this stage. A later server stage may expose `/dc/v1` beside
the compatible API. Clients are not rewritten here. Source Compose
starting Quantum is not A5 completion.

## What this stage does not do

- No `/dc/v1` HTTP server, schema package, or client adapter.
- No default Compose switch or launcher change.
- No desktop event-payload change.
- No A3 graph, tool, or middleware port.
- No A4 migrate-on-consent implementation.
- No CHANGELOG edit.
- No claim that hosted CI ran.
