# `/dc/v1` Quantum server design stage

Status: historical `/dc/v1` operations stage of A2. Grounding revision
`67a4ab3515643b4a8e9988944bf1ba504c98db48`. This document records the
then-preview Quantum HTTP surface for the resource contract in
[dc-v1-contract.md](dc-v1-contract.md). The v3.0.0 new-install runtime now
uses Quantum by default; this stage record does not qualify v2 upgrades.

The first server stage mounted list, attach, and transcript observe.
This stage adds prepare, start, message, cancel, and the live
`Last-Event-ID` stream on the same Quantum preview. Desktop Work
execution-record event parity is recorded in
[desktop-event-parity.md](desktop-event-parity.md).

New public routes follow
[ADR-0021](../adr/0021-expose-dc-v1-beside-compatible-api.md) and
[ADR-0022](../adr/0022-expose-remaining-dc-v1-operations.md). Plugin
contracts under `packages/decepticon-core` are unchanged.

## Mount

`decepticon-quantum-server` merges these routes with the compatible API
and the existing `/_decepticon` operator routes. The published v3.0.0 Compose
stack starts that Quantum server on service `langgraph`. The earlier v2.2.2
Python LangGraph image did not serve
`/dc/v1`. `GET /dc/v1` reports `default_path: false`. Source Compose
starting Quantum is not A5 completion.

The handlers use the same process through loopback `/threads`,
`/threads/{id}/state`, and `/threads/{id}/runs`. Existing CLI, TUI, MCP,
and desktop callers keep the LangGraph-compatible routes. Preparation
is not execution.

## Routes

| Method and path | Operation |
|---|---|
| `GET /dc/v1` | Contract identity, resource names, and this stage's operations |
| `GET /dc/v1/engagements` | List Engagement names from bound thread metadata |
| `POST /dc/v1/engagements` | Prepare a bound Session without starting an Attempt |
| `GET /dc/v1/engagements/{engagement}/sessions?workspace=` | List Sessions for one Engagement and workspace |
| `GET /dc/v1/sessions/{session}?engagement=&workspace=` | Attach: read one Session after both bindings match |
| `GET /dc/v1/sessions/{session}/events?engagement=&workspace=&after_index=&limit=` | Observe committed transcript Events by `after_index` |
| `POST /dc/v1/sessions/{session}/attempts?engagement=&workspace=` | Start an Attempt on a bound Session |
| `POST /dc/v1/sessions/{session}/messages?engagement=&workspace=` | Append an operator message and start or enqueue an Attempt |
| `POST /dc/v1/sessions/{session}/cancel?engagement=&workspace=` | Cancel the active Attempt |
| `GET /dc/v1/sessions/{session}/attempts/{attempt}/stream?engagement=&workspace=` | Observe live Events; resume with `Last-Event-ID` |

`GET /dc/v1` reports `default_path: false`. Session attach, observe,
start, message, cancel, and live stream require `engagement` and
`workspace`. A missing binding is rejected. A foreign Engagement or
workspace returns not found. An unbound Session returns conflict and
still requires explicit adoption.

Prepare requires engagement, workspace, and role on create. Reusing a
foreign Session id returns not found. Reusing a Session with a different
role returns conflict. A provided Session id must be a UUID. Start and
message keep the bound Session role. Message accepts `/model` the same
way MCP `decepticon_send_message` does, and `resume` for a paused
question. Compatible 4xx responses keep their status. Transcript
observe returns `after_index`, `next_index`, and Event windows from
committed thread messages. An empty transcript is a valid page. Live recovery uses the
Event id / `Last-Event-ID` bound to the same Session and Attempt, with
`cancel_on_disconnect=0`. A lost cursor is not permission to rerun the
original start POST. Desktop `after_sequence` is not accepted here.

Cancel stops every pending or running Attempt on the Session, preferring
the running Attempt first, and waits until those Attempts leave the
active set. Cancel of a missing active Attempt returns an ordinary empty
result. Cancel does not delete conversation state, workspace files,
credentials, or volumes. RoE validation stays fail-closed on the
existing operator route and on the compatible run path.

## What this stage does not do

- No default Compose switch or launcher change.
- No CLI, TUI, MCP, or desktop client rewrite.
- No desktop event-payload change.
- No A3 graph, tool, or middleware port.
- No CHANGELOG edit.
- No claim that hosted CI ran.
