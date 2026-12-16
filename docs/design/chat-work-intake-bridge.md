# Work-owned Quantum intake bridge

Status: implementation contract; the installed Works preview does not yet call a model.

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

Use an owned Quantum API child for the first integration because the registered
graph, model routing, and checkpoint lifecycle already live in `bin/server.rs`.
The desktop host must launch that child with a private endpoint and bounded
readiness handshake, verify graph registration, and bind every created thread
to its work before accepting runs. The work service, rather than the renderer,
speaks to this child. A plain user-provided API URL is insufficient: it lacks
process ownership and could disclose the interview. The child must be stopped
and reaped with the host and must not start an OpenShell sandbox during intake.
If the Quantum API cannot provide a private authenticated endpoint and durable
run IDs, move the tool-free graph invocation and checkpoint saver into the
trusted work process instead; do not fall back to an unauthenticated loopback
service. Resolve the model source in the launcher before the first turn, then
show a recoverable setup error when it is absent.

## Verification required before calling this connected

- A real configured model asks a question after the first work message, and
  the question reappears after desktop restart from the same work timeline.
- Reusing a request ID does not create a second user turn or model run.
- A killed host during a run preserves `uncertain` and never auto-replays it.
- The intake graph exposes no shell, browser, network, sandbox, RoE approval,
  or execution tool; a work without approved RoE has zero OpenShell sandboxes.
- A different work or renderer cannot read or resume the first work's thread.
