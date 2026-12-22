# Work-owned Quantum intake runner

Status: implementation contract for the step after the merged v2 intake
timeline. The private `WorkStore` is the authority for intake turns. The
existing `decepticon_intake` Quantum graph has no tools and cannot grant RoE
or sandbox access.

## Conversation ownership

One generated work ID owns one logical intake conversation pinned to
`decepticon_intake` and a workflow revision. The conversation ID is generated
by the trusted service, never supplied by a renderer. The graph is invoked
with the complete bounded work transcript for each turn. For this tool-free
graph, the trusted work timeline is the sole durable conversation checkpoint;
there is no second Quantum saver copy to reconcile. Execution graphs retain
their separate Quantum saver and cannot reuse an intake conversation.

The earlier [chat-first target](chat-first-engagement-desktop.md) describes
distinct intake and execution threads. Here the intake thread is a logical
work-owned purpose pin with its full transcript in `WorkStore`. If intake
acquires tools or side effects, it needs a new checkpoint/admission design
before those capabilities are added.

## State transitions

`pending -> running -> completed` records a claimed turn, accepted assistant
reply and final persisted answer. A startup scan changes interrupted `running`
turns to `uncertain`; an uncertain or blocked turn prevents later pending
turns from dispatching automatically. A missing model configuration leaves
the turn pending. A failure after claim becomes uncertain. A pre-call
transcript error becomes blocked. The service never automatically replays a
model request whose result might have been received before a crash.

The claim transaction checks the work state, the preceding turns and the
immutable conversation purpose before the model call. It records the model
route on each claimed turn. The input contains at most 64 turns and 2 MiB of
text. An oversized transcript stays visible and blocked instead of silently
losing scope facts. The service accepts only a final assistant text response
without tool calls, then persists it atomically with `completed`.

The native host owns the private work server. Both the bearer-authenticated
loopback protocol and the same-user Unix socket or Windows named pipe carry
the same intake engine. Model configuration is inherited by the server from
the trusted host environment. The renderer never receives the service secret,
model key, database path or logical conversation ID. The current desktop reads
the saved timeline on work selection; live reply observation is a separate
UI task. This runner does not
extract or approve RoE, create a sandbox or start execution.
The later RoE approval transition must stop new intake claims and submissions
for that work; execution chat belongs to a separately pinned conversation.

## Verification

Use a deterministic tool-calling model to assert that the graph exposes zero
tools and cannot dispatch a tool call. Exercise first and follow-up turns,
reopen, duplicate request ID, missing model, simultaneous requests, bounded
context, crash after claim and uncertain recovery on the actual SQLite store.
Run native Windows migration and loopback tests as well as the Linux Rust gate.
A real configured model conversation and rendered chat are product gates for
the later native bridge, not claims of this storage/runner slice.
