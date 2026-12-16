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

## Structured scope suggestion and trusted review

The intake graph produces conversational text. A separate tool-free structured
extraction graph now runs after a completed turn. It receives only the bounded saved
transcript for the selected work, require one strict `ScopeSuggestion` JSON
object with explicit unknown fields, and reject extra keys, oversized output,
missing authorization facts, or a work ID supplied by the model. Map the
suggestion into `ScopeDraft`; the host supplies the work ID. Pass the draft
through reviewed RoE preflight and OpenShell policy compilation before saving
a versioned candidate. Incomplete or invalid extraction leaves editable fields
unfilled. A model suggestion never approves a work. The extractor runs at most
120 seconds and can consume an additional model call per turn.
Extraction uses the bounded completed WorkStore transcript rather than renderer
text. Persist `source_turn_id` and
the intake conversation revision with the suggested candidate. If a later
completed turn supersedes it, the card must show that the source is older and
require a new candidate before approval. The model cannot choose or alter
these provenance fields. A delayed extraction cannot replace a newer operator
edit or attach to a superseded turn. Missing facts stay explicitly unknown in the
suggestion; they cannot become placeholder values in approved RoE bytes.

The implemented operator path accepts typed `ScopeDraft` from the in-chat card.
The service normalizes scope targets and generates exact JSON bytes, then
returns a candidate ID, version, document SHA-256 and policy SHA-256. Editing
any field removes the displayed digest until another server validation succeeds.
The card can reveal the exact JSON but has no approval action yet. Browser demo
mode does not present this native-only card.

The future trusted approval request is `roe_approve { id: WorkId,
candidate_id: UUID, displayed_sha: SHA256 }`. It must originate from an
explicit operator action on the current displayed candidate. The host must
recheck candidate ID and digest, current preflight and policy, and protected
file identity before create-only publication. Status reads and execution
admission must revalidate the published bytes and policy instead of trusting
an `approved` database flag. No approval request is exposed through stdio or
Tauri until native Linux and Windows publication/recovery tests pass.

The admission bridge first asks WorkStore for a transient snapshot of an
already approved work. It compares the receipt with the originating candidate,
the latest completed intake turn, owned paths, the exact published RoE bytes and
the current reviewed policy digest. The snapshot is an input to later live
checks, not a run grant. It neither reconciles a pending receipt nor creates a
sandbox. Work execution still needs the current time window, capability grants
and a single verified OpenShell binding.
Path reconciliation during this lookup may create a missing workspace parent
or record a path conflict; the snapshot grants no execution authority.

The trusted WorkStore window check accepts an injected observation instant and
reads only the exact approved RoE receipt tied to that snapshot. It requires
at least one well-formed authorized interval, rejects malformed authorized or
blackout intervals, and uses a half-open interval: the exact end is outside.
The result contains the matching end clipped to the next blackout start. It
is a transient observation, not a run or sandbox capability. The host must
use a fresh clock and recheck approval, file, policy and window immediately
before each target-facing tool dispatch, including after asynchronous sandbox
provisioning; a model must not choose the observation instant.

Source tests use an injected model response for a complete typed proposal,
null authorization rejection, extra-key rejection, output bound, provenance,
and delayed model output losing to an operator edit. Still required: a real
configured-model conversation in Korean and English, adversarial transcript
injection and rendered card verification. Until then, suggestion quality is
unqualified.

## Verification required before calling this connected

- A real configured model asks a question after the first work message, and
  the question reappears after desktop restart from the same work timeline.
- Reusing a request ID does not create a second user turn or model call.
- A killed host during a run preserves `uncertain` and never auto-replays it.
- The intake graph exposes no shell, browser, network, sandbox, RoE approval,
  or execution tool; a work without approved RoE has zero OpenShell sandboxes.
- A different work or renderer cannot read or resume the first work's conversation.
