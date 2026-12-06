# Rust event-log migration verification — 2026-12-06

The Python LangGraph agent writes model and tool events to the engagement's
`events.jsonl`. The Rust Quantum Agent graph now writes the same event types
and field names from its `event-log` middleware slot. This is one part of the
agent-runtime migration. The default Compose service still runs Python.

The middleware owns the file path and appends each event under a file lock.
An alternative writer service would add a queue and a second process to the
local runtime. Direct writes preserve event order and the existing JSONL
consumer contract. The Linux container writer locks and syncs each line to
disk.

The Rust path accepts an existing engagement directory under `/workspace`.
It resolves the workspace path and refuses one outside that root. It opens
`events.jsonl` relative to the checked directory without following a final
symlink and rejects hard-linked or non-file targets. An unavailable workspace
or failed write records a warning and does not stop the agent. Direct
non-Unix runtime writes currently fail closed. The planned Windows and macOS
desktop clients will use the Linux Docker runtime.

Tool arguments retain scalar flags but replace strings and collections with
size tags. Secret-named fields become `***REDACTED***`.

Focused Rust tests exercised argument redaction, model usage and stop fields,
tool result shape, workspace confinement, symlink and hard-link refusal, 32
concurrent file writes, and a Quantum graph that made two model calls around
one tool call. Nine focused tests passed. The graph wrote six events in the
expected order and did not persist the tool's secret
argument. The test used `GenericFakeChatModel` only under `#[cfg(test)]`.
The server constructs `ChatOpenAi` from the configured model URL, name, and
key file for real use.

The new log's mode matched a regular file created under the same process
umask. A separate `debian:bookworm-slim` container running as UID 10002 read
the Rust-created log through a read-only bind mount. The ignored Docker
integration test passed when run explicitly.

The local event file does not yet reproduce the Python middleware's optional
research telemetry. Live CLI/TUI, real model, and full Docker integration
remain part of the migration acceptance gate. The shared build coordinator
currently requires 25 GiB of free C: space for full builds; this focused
unit does not claim a completed v3.0.0 cutover.
