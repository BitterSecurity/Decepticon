# Protected work run observations

The desktop needs saved assistant chat, progress, finding and evidence observations for each engagement run. They belong to the trusted work host, outside the OpenShell-mounted workspace.

| Shape | Result |
| --- | --- |
| Per-work JSONL in the mounted workspace | Agent and sandbox processes can alter the desktop's history; cursor recovery needs partial-line repair. |
| Append-only rows in the protected WorkStore index | One SQLite owner gives durable ordered cursors and work/run-scoped reads. |

Choose the WorkStore index. `WorkRunEventData` is a tagged set of assistant, progress, finding, evidence and status projections. Each event references an intent; work ownership is read from that intent rather than duplicated in the event row. The host may append only against a claimed work ID, intent ID and generation; the insert checks the current claim in one SQLite statement. The UI later reads bounded pages using a cursor. No API accepts a workspace path or raw tool output. Payloads have a 256 KiB limit. The trusted graph adapter must redact or omit secrets before projection.

This ledger is not a Quantum checkpoint. A later execution host needs a separate work-owned `Saver` and a bounded bridge from Quantum's synchronous event callback to durable writes, with cancellation and drain on write failure. The host must derive its graph backend from the verified work binding and repeat live admission for target-facing calls. This change exposes no Start action or sandbox tool.
