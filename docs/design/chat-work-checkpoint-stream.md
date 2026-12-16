# Protected Quantum execution record for desktop work

## Goal

The native work host runs the same Quantum coordinator as the OSS API after an
explicit operator Start. One claimed work run owns its checkpoint thread and a
cursor-readable observation stream. Neither the graph state nor a sandbox tool
chooses the work, database, thread, or event destination.

## Storage shapes

| Shape | Consequence |
| --- | --- |
| Create a checkpoint SQLite file in each work's trusted-state directory | Physical separation is clear, but opening another mutable file by path requires new Windows and Linux no-follow, owner and rename checks. |
| Put Quantum checkpoint tables beside work events in the already protected `WorkStore` index | The work service already owns and guards this file. A thread derived from the protected claim gives logical isolation, but concurrent SQLx and saver connections need a measured busy-timeout and restart test. |

Choose the protected index, subject to a same-file identity check for the
saver connection. The host opens the Quantum `SqliteSaver` only after `WorkStore`
has validated and held the index path, proves that the saver opened that same
file, and configures its connection for the same WAL and busy-timeout policy.
If the current SQLite API cannot prove the opened file identity, use a custom
`CheckpointSaver` over the guarded index connection instead of accepting a
path-only assertion. The saver handle never leaves the work process. The thread
identity is derived only from typed `ClaimedWorkRun` fields: work ID, intent ID
and generation. A UI request cannot supply or resume a thread.
The existing `Graph::invoke` path uses a null saver, so execution must call
Quantum `invoke` or `invoke_v2` with `Saver::new(SqliteSaver)`.

## Event ordering and failure

The graph factory receives one work-owned backend from `WorkBinding`. Its
legacy event middleware writes under `/workspace` based on graph state and is
not a desktop event source. The desktop graph path must inject a protected
event sink and keep `workspace_path` out of authority decisions.

Quantum's `invoke` callback is synchronous. A later host adapter projects
`Messages`, `Tools` and selected `Custom` events into bounded, typed records,
then hands them to one ordered persistence task. Persist before notifying the
UI. A full queue or failed write requests cooperative cancellation and marks
the claimed generation `NeedsAttention`; it cannot silently drop findings or
resume target actions. At run end, await the queue drain before publishing a
terminal status. On restart, interrupted claims remain `NeedsAttention`; the
host may inspect checkpoints and events but must not replay an uncertain tool.

Raw tool arguments, credentials and unbounded model state are not observation
payloads. Findings and evidence records carry stable IDs and bounded summaries;
the future artifact reader must validate work ownership on each fetch. The
checkpoint may hold detailed agent state, so it stays in protected host storage
and is never mounted into OpenShell or returned wholesale to the UI.

## Required verification before Start

Test fresh run, callback ordering, durable restart, saver and SQLx write
contention, wrong work or generation, RoE or live sandbox change, time expiry,
queue overflow, saver failure after a tool call, and duplicate Start. Then run a
real OpenShell engagement through the packaged Windows Tauri host and inspect
chat, progress, findings and evidence against the same work ID. Keep Start
hidden until those checks pass.
