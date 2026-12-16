# Work-scoped Quantum observations

The work host needs durable chat and progress records from one claimed Quantum run. A graph event may contain model state, tool arguments, tool output, or credentials. The renderer receives only projected records from the protected work index.

Two shapes were considered. A synchronous callback could block on each SQLite insert. That would tie the graph loop to SQLx scheduling and make callback reentry and cancellation difficult to reason about. A bounded channel with one writer keeps ordering explicit and lets the callback request cancellation when capacity is exhausted. The implementation uses the bounded channel.

`WorkCheckpoint::invoke_observed` owns the saver, exact claim, thread ID, graph callback, cancellation control, and writer lifetime. It rechecks the claim before invocation, before each event append, and after the writer drains. The callback emits only a final root assistant string and sanitized tool lifecycle names. It discards raw tool input and output. A full or closed queue, invalid projection, graph failure, expired claim, or failed append marks that exact run generation for attention. The method returns only after the writer has stopped.

The v10 work index records one invocation start per intent in `work_run_invocations`. An atomic insert requires the exact claimed generation. A second checkpoint handle cannot start the same Quantum thread. The caller supplies the cancellation handle so the future native host can stop its run without replacing control inside the adapter. The latest root state alone determines the saved final answer.

After the start record, an invocation guard owns the event writer until its drain finishes. Dropping the invocation cancels Quantum, aborts the writer, and schedules a generation-scoped `NeedsAttention` transition in the current Tokio runtime. Service startup marks interrupted claims for attention when the runtime itself shuts down before that transition can run.

This is an internal execution prerequisite. It does not expose a desktop Start command or event reader. It also does not end a successful claimed run; the host must add an atomic terminal transition before surfacing a completed status. Native OpenShell execution and Windows packaging remain separate gates.
