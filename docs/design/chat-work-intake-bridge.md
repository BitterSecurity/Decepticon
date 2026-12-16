# Work-owned Quantum intake bridge

Status: direct graph integration in progress; native build and real model verification pending.

The first message is committed with its generated work ID before provisioning. Once
both paths verify, the private work server can start a model turn. It uses the
tool-free `decepticon_intake` graph and pins one logical conversation to the
work ID, intake purpose and workflow revision. Each claimed turn records its
model route for audit, so a launcher model change does not strand the work. It never reuses an
execution or Soundwave conversation. The work database owns this binding;
the renderer cannot supply a conversation ID.

## Durable records

Schema v2 adds ordered `intake_turns` with work ID, request ID, exact user
content and optional assistant content. Schema v3 adds the immutable
`intake_conversations` binding and running/blocked states. The existing first
message and create request ID become the first pending turn without changing
their bytes or work ID. Migration keeps v0/v1/v2 work recovery intact.

`submit_intake_turn(work_id, request_id, text)` commits the user message and a
`pending` turn in one transaction. A repeated request ID with identical bytes
returns the same turn; different bytes return `request_conflict`. The worker
marks a turn `running` before calling the graph. After a response, it commits
assistant text and `completed` status together. On restart, a running turn
becomes `uncertain` and is not replayed, because the model call may have
completed without a local receipt. A model configuration error before dispatch
leaves `pending` and a recoverable work. A pre-call context error becomes
`blocked`; the UI shows that the saved work needs attention.

The stdio protocol needs `intake_send {work_id, request_id, text}` and
`timeline {work_id, after_sequence, limit}`. The Tauri host forwards typed
requests; the renderer never sees model credentials, database paths, or the
logical conversation ID. The UI shows saved user turns and dispatch status,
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
`decepticon_intake` and workflow revision. It records the initial model route;
each later turn records the route actually used. It is a logical intake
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
The current bound is 64 turns and 2 MiB of transcript text. A blocked work
preserves the complete record; the operator can start a new work. Editing or
summarizing the old record needs a separate trusted recovery action.

## Verification required before calling this connected

- A real configured model asks a question after the first work message, and
  the question reappears after desktop restart from the same work timeline.
- Reusing a request ID does not create a second user turn or model call.
- A killed host during a run preserves `uncertain` and never auto-replays it.
- The intake graph exposes no shell, browser, network, sandbox, RoE approval,
  or execution tool; a work without approved RoE has zero OpenShell sandboxes.
- A different work or renderer cannot read or resume the first work's conversation.
