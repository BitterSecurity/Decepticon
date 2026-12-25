# Desktop Work execution-record event parity

Status: desktop event-parity stage of A2. Grounding revision
`05ea911133d94370e278668ce328df6dc606b90b`. This document records how
desktop Work execution-record events carry the same content as the TUI.
It does not switch the default runtime or rewrite CLI, TUI, or MCP.

The design requires that parity in
[A2 Runtime contract](rust-quantum-migration-design.md). The TUI event
types are listed in [dc-v1-contract.md](dc-v1-contract.md). Earlier A2
stages recorded the LangGraph-compatible surface, `/dc/v1` names, and
the Quantum preview `/dc/v1` server. Those records are
[runtime-contract.md](runtime-contract.md),
[dc-v1-contract.md](dc-v1-contract.md), and
[dc-v1-server.md](dc-v1-server.md).

New public fields on the existing Work quantum-run readback follow
[ADR-0023](../adr/0023-carry-tui-content-on-work-execution-records.md).
Plugin contracts under `packages/decepticon-core` stay unchanged.

## Content

CLI, TUI, MCP, and the desktop app stay clients. Desktop reads Work
execution records from the same Rust `work_server` and Quantum Agent
runtime that own Work state. This stage does not add a desktop-only
backend for the event path.

Work invocation now streams `custom` events with messages, updates, and
tools. Durable observations keep bounded assistant text, tool input or
output, structured `ask_user_question` interrupts, RoE time-window
pauses, delegated `subagent_*` transcript lines, and budget custom
payloads. `GET /v1/works/{work}/execution-intents/{intent}/quantum-run`
returns typed `content` on each event:

- `ai_message` for assistant text
- `tool_result` or `bash_result` for tool lifecycle text
- `ask_user_question` for paused questions, including header, options,
  `multi_select`, and `allow_other`
- `subagent_start`, `subagent_message`, `subagent_tool_call`,
  `subagent_tool_result`, and `subagent_end` for delegated transcript
  lines
- `budget` for `budget_usage`, `budget_warning`, `budget_exceeded`, and
  event-budget exhaustion
- `status` for run lifecycle, graph stop, and a `decepticon.time_window`
  pause with `code` and `detail`

After the current execution intent is found, a missing quantum-run
readback stays an error. Desktop does not treat that miss as an empty
record.

The response still omits the store payload and `call_id_sha256`. User
messages stay on intake turns (`user_content`). Desktop
`work_execution_record` reads the current execution intent, pages
quantum-run, and renders those events beside the saved intake
conversation.

Historical observations written before this stage can show only the
fields that were stored. Tool text, question bodies, and USD budget
were not persisted then, so a reread cannot invent them.

## What this stage does not do

- No default Compose switch or launcher change.
- No CLI, TUI, or MCP rewrite.
- No `/dc/v1` Event adapter for CLI threads.
- No join of Work IDs to thread IDs.
- No A3 graph, tool, or middleware port.
- No CHANGELOG edit.
- No claim that hosted CI ran.
