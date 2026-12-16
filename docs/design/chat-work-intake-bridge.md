# Work-owned Quantum intake bridge

Status: direct graph integration in progress; native build and real model verification pending.

The first message is committed with its generated work ID before provisioning. Once
both paths verify, a separate intake dispatcher can start a model turn. The
dispatcher must use `decepticon_intake`, whose graph has no tools, and must pin
one Quantum thread to the work ID, intake purpose, and workflow revision. It
must never reuse an execution or Soundwave thread. The work database owns the
binding; a renderer-supplied thread ID has no authority.

## Durable records

Schema v2 adds ordered `intake_turns` with work ID, request ID, exact user
content, optional assistant content, state, and optional Quantum thread/run
IDs. A later bridge must add an immutable work-owned thread binding before
dispatch. The existing first message and create request ID become the first pending turn
without re-writing their content or changing the work ID. Migration must keep
v0/v1 work recovery intact and reject malformed bindings.

`submit_intake_turn(work_id, request_id, text)` commits the user message and a
`pending` turn in one transaction. A repeated request ID with identical bytes
returns the same turn; different bytes return `request_conflict`. The worker
records `dispatching` intent before POST; the Quantum API normally assigns a
run ID in its response, so a crash before receiving it is uncertain. After the model
returns, it commits the assistant message and `completed` status together, then
publishes the timeline. A crash after dispatch but before projection becomes
`uncertain`: do not silently re-run a possibly side-effecting request. The
operator can inspect the Quantum run and explicitly reconcile it. A model
configuration error before dispatch leaves `pending` and a recoverable work.

The stdio protocol needs `intake_send {work_id, request_id, text}` and
`timeline {work_id, after_sequence, limit}`. The Tauri host forwards typed
requests; the renderer never sees model credentials, database paths, or raw
Quantum thread IDs. The UI shows saved user turns, pending/uncertain status,
and assistant questions from the durable timeline. It must not imply that a
pending or unavailable model answered.

## Process choice

Two shapes were considered. An owned Quantum API child would reuse the HTTP
thread API, but its default checkpoint store is in memory; durable production
mode requires Postgres and Redis. It also adds a second child, private
authentication, a port ownership proof, and cross-process recovery. The local
work server therefore calls the existing tool-free `agent::intake` Quantum
graph directly. Quantum's null saver is intentional here: the trusted WorkStore
is the authoritative checkpoint and supplies the complete bounded conversation
to every graph call. A generated work-owned conversation ID pins
`decepticon_intake`, workflow revision, and model route. It is a logical intake
conversation, not a Quantum API thread ID. This is an accepted deviation from
the earlier owned-child proposal; the model graph and role catalog stay shared
with the CLI/TUI runtime.

The stdio request commits a pending turn and returns before model work begins.
The work server marks it running before the model call; after an interruption,
running becomes uncertain without replay. Missing model setup leaves the turn
pending, including across a restart. One in-flight turn per work preserves
question/answer order. History that exceeds the context bound is blocked
visibly rather than silently truncating scope facts. Approval, execution and
OpenShell remain outside this graph.

## Verification required before calling this connected

- A real configured model asks a question after the first work message, and
  the question reappears after desktop restart from the same work timeline.
- Reusing a request ID does not create a second user turn or model run.
- A killed host during a run preserves `uncertain` and never auto-replays it.
- The intake graph exposes no shell, browser, network, sandbox, RoE approval,
  or execution tool; a work without approved RoE has zero OpenShell sandboxes.
- A different work or renderer cannot read or resume the first work's thread.
