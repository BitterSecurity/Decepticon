# `/dc/v1` first server stage

Status: second `/dc/v1` stage of A2. Grounding revision
`bb984bd946f4800442ffffe236af067162915afc`. This document records the
first Quantum preview HTTP surface for the resource contract in
[dc-v1-contract.md](dc-v1-contract.md). It does not switch the default
runtime or rewrite clients.

The design names later A2 units as owners of the `/dc/v1` server and
desktop event parity. The contract freeze said a later server stage may
expose `/dc/v1` beside the LangGraph-compatible API. This stage does
that on the Quantum preview only.

New public routes follow
[ADR-0021](../adr/0021-expose-dc-v1-beside-compatible-api.md). Plugin
contracts under `packages/decepticon-core` are unchanged.

## Mount

`decepticon-quantum-server` merges these routes with the compatible API
and the existing `/_decepticon` operator routes. The default Python
`langgraph` image does not serve `/dc/v1`. Compose default stays the
Python LangGraph path.

The handlers read the same process through loopback `/threads` and
`/threads/{id}/state`. They do not start an Attempt.

## Routes in this stage

| Method and path | Operation |
|---|---|
| `GET /dc/v1` | Contract identity, resource names, and this stage's operations |
| `GET /dc/v1/engagements` | List Engagement names from bound thread metadata |
| `GET /dc/v1/engagements/{engagement}/sessions?workspace=` | List Sessions for one Engagement and workspace |
| `GET /dc/v1/sessions/{session}?engagement=&workspace=` | Attach: read one Session after both bindings match |
| `GET /dc/v1/sessions/{session}/events?engagement=&workspace=&after_index=&limit=` | Observe committed transcript Events by `after_index` |

`GET /dc/v1` reports `default_path: false`. Session attach and observe
require `engagement` and `workspace`. A missing binding is rejected. A
foreign Engagement or workspace returns not found. An unbound Session
returns conflict and still requires explicit adoption.

Transcript observe returns `after_index`, `next_index`, and Event
windows from committed thread messages. An empty transcript is a valid
page. Live recovery still uses the compatible `Last-Event-ID` stream.
Desktop `after_sequence` is not accepted here.

## What this stage does not do

- No default Compose switch or launcher change.
- No CLI, TUI, MCP, or desktop client rewrite.
- No prepare, start, message, cancel, or live `/dc/v1` stream.
- No desktop event-payload change.
- No A3 graph, tool, or middleware port.
- No CHANGELOG edit.
- No claim that hosted CI ran.
