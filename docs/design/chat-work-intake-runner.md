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

This runner depends on the shared role-model placeholder validation in
[#1494](https://github.com/BitterSecurity/Decepticon/pull/1494). Until that
change is merged and this branch is rebased, a template model value such as
`todo` can be selected, causing a failed first call to mark a turn uncertain
instead of leaving it pending. Keep placeholder rules in the shared catalog.

The claim transaction checks the work state, the preceding turns and the
immutable conversation purpose before the model call. It records the model
route on each claimed turn. The input contains at most 64 turns and 2 MiB of
text. An oversized transcript stays visible and blocked instead of silently
losing scope facts. The service accepts only a final assistant text response
without tool calls, then persists it atomically with `completed`.

The native host will own the private work server and its model configuration.
The renderer never receives the service secret, model key, database path or
logical conversation ID. A later Tauri bridge reads the same timeline and
shows pending, uncertain and blocked states as such. This runner does not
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
