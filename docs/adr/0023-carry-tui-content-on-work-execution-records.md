# 0023. Carry TUI content on Work execution records

- **Status:** Proposed
- **Date:** 2026-12-26
- **Related:** [0022-expose-remaining-dc-v1-operations.md](0022-expose-remaining-dc-v1-operations.md), [desktop-event-parity.md](../architecture/desktop-event-parity.md), [dc-v1-contract.md](../architecture/dc-v1-contract.md), [QUALITY_BAR.md](../QUALITY_BAR.md)

## Context

A2 requires desktop Work execution-record events to carry the same
content as the TUI: messages, tool calls, questions, budget, and status.
QUALITY_BAR keeps new public API surface at zero unless an ADR lifts
that cap.

The Work quantum-run readback already exists. It returned sequence,
kind, and created time, and dropped the observation body. Intake turns
still expose only user and assistant text. Un-redacting the old payload
cannot recover tool text, question bodies, or USD budget, because
projection discarded those fields and the Work stream did not include
custom budget events.

## Decision

The existing Work quantum-run readback adds a typed `content` object on
each event. Durable observations store bounded tool text, structured
questions, RoE time-window pause code and detail, delegated
`subagent_*` transcript lines, and budget amounts. Desktop reads the
current execution intent and that readback through a new
`work_execution_record` command on the same Rust `work_server` and
Quantum Agent runtime used by the other clients. The store payload and
hashed tool call id stay off the HTTP response. A current intent with a
missing quantum-run readback is an error, not an empty record.

The default Compose path does not change. CLI, TUI, and MCP keep their
current routes. `/dc/v1` Event mapping for thread transcripts stays a
later adapter concern.

## Consequences

- **Easier:** the desktop Work transcript can show the same execution
  content the TUI already shows for messages, tools, questions, budget,
  and status.
- **Harder:** observation payloads now hold bounded tool and question
  text, so readback review must keep secrets out of lifecycle fields
  that were previously hashes only.
- **Given up:** this stage does not switch the default runtime, rewrite
  other clients, or recover content that older observations never stored.
- **Migration:** none. Existing installs keep the current default path.
  New Work runs persist the richer observations going forward.

## Alternatives considered

- **Return the raw store payload:** rejected because the readback must
  keep `call_id_sha256` and internal payload shape off the client.
- **Rewrite desktop onto `/dc/v1` in this stage:** rejected because Work
  identity is still separate from CLI thread identity.
- **Leave desktop on intake turns only:** rejected because the design
  requires execution-record events to carry TUI content.
