# Checkpoint preservation, read, and resume

Measured on 2026-12-26 KST. The isolated worktree HEAD was
`bd87ef9f8f13202855ca584f9b909397c9a13bcb`. The live measurement used
binaries built from `c370c5aa6112987aa4d032a9e4a98a1e0cb94fa7`. Rebuilding
`server` and `legacy_checkpoint_audit` at `bd87ef9f` produced identical
SHA-256 binaries. `legacy_checkpoint_audit` was
`8a4a4826d25e858c3b6f768428afabcedcecce0d9a64b7c05034f189b138aff9`.
`server` was
`95e31ab9f0722e09d1e1c4a983cd7618c306065bff895ade3592967f32bbfd76`.
The only file that changed between those commits is
`runtime/quantum-agent/src/search/runtime/attestation.rs`.

Published `ghcr.io/bittersecurity/decepticon-langgraph:2.2.2` and
`:latest` shared image digest
`sha256:dfebfd8b01cab108abd66ce83b0ba30c4fbc43d3334b53c3504021f6640811cb`.
That image ran `decepticon 2.2.2`, `langgraph-api 0.10.0`, and
`langgraph 1.2.17` on `127.0.0.1:2024`. The current main source API ran
`decepticon 0.0.0`, `langgraph-api 0.16.6`, `langgraph 1.2.17`, and
`langgraph-runtime-inmem 0.36.9` on `127.0.0.1:2026`. Quantum main ran as
an in-memory server on `127.0.0.1:2025` with `DECEPTICON_PLUGINS=standard`
and a dummy unused model route. No local model ran. No model request was
made.

Each source held six fixture threads. The fixtures were written with
`POST /threads/{id}/state`, not a model run. Reads used
`GET /threads/{id}/state`. The preservation hash is the SHA-256 of the
sorted `{thread, state}` pairs, serialized as compact JSON with sorted
keys.

## Commands

```text
scripts/dev-rust.sh +1.100 build --locked --bin legacy_checkpoint_audit
legacy_checkpoint_audit http://127.0.0.1:2024 http://127.0.0.1:2025
legacy_checkpoint_audit http://127.0.0.1:2026 http://127.0.0.1:2025
legacy_checkpoint_audit http://127.0.0.1:2025 http://127.0.0.1:2025
legacy_checkpoint_audit <legacy> http://127.0.0.1:2025 --verify-session <uuid>
```

The inventory commands exited 0. `--verify-session` reads a saved
session. It does not resume a run. Every Python `--verify-session` call
exited 1. Quantum `--verify-session` was not run, because that flag
requires distinct origins.

## Cell values

Table cells use only `preserved`, `readable`, `unsupported`,
`not measured`, and `not applicable`. `preserved` means the source hash
matched before and after inventory, and the original still read.
`readable` means `GET` state still returned the fixture messages or the
empty state. Empty resume on the source runtime is `not applicable`,
because there is no conversation to resume. Empty Python resume on
Quantum is `unsupported`. Source-runtime resume of a nonempty
conversation is `not measured`. Python-to-Quantum resume is
`unsupported`. Quantum native resume is `not measured`.

## Support table

| source version | combination | preserve original | read original | resume on source runtime | resume on Quantum | evidence |
|---|---|---|---|---|---|---|
| 2.2.2 | empty unscoped | preserved | readable | not applicable | unsupported | idle, no checkpoint, empty values, no messages. `--verify-session` exit 1, `legacy session: saved session identity mismatch`. |
| 2.2.2 | empty bound | preserved | readable | not applicable | unsupported | idle, no checkpoint, empty values, no messages. `--verify-session` exit 1, `legacy session: saved session identity mismatch`. |
| 2.2.2 | completed bound | preserved | readable | not measured | unsupported | idle, next `[]`, checkpoint present, messages `fixture question` then `fixture answer`. `--verify-session` exit 1, `Quantum session API returned HTTP 404 Not Found`. |
| 2.2.2 | pending update | preserved | readable | not measured | unsupported | interrupted, next `WorkflowMiddleware.before_agent`, messages `pending question` then `pending answer`. `--verify-session` exit 1, `legacy session: saved session is not complete`. |
| 2.2.2 | historical graph_id-only completed | preserved | readable | not measured | unsupported | idle, next `[]`, messages `historical question` then `historical answer`, thread metadata has `graph_id` and no engagement binding. `--verify-session` exit 1, `unsupported saved session: missing thread binding or verifiable saved run`. |
| 2.2.2 | completed search_state | preserved | readable | not measured | unsupported | idle, next `[]`, nonempty `search_state`, messages `channel question` then `channel answer`. `--verify-session` exit 1, `Quantum session API returned HTTP 404 Not Found`. |
| main | empty unscoped | preserved | readable | not applicable | unsupported | idle, no checkpoint, empty values, no messages. `--verify-session` exit 1, `legacy session: saved session identity mismatch`. |
| main | empty bound | preserved | readable | not applicable | unsupported | idle, no checkpoint, empty values, no messages. `--verify-session` exit 1, `legacy session: saved session identity mismatch`. |
| main | completed bound | preserved | readable | not measured | unsupported | idle, next `[]`, checkpoint present, messages `fixture question` then `fixture answer`. `--verify-session` exit 1, `Quantum session API returned HTTP 404 Not Found`. |
| main | pending update | preserved | readable | not measured | unsupported | interrupted, next `WorkflowMiddleware.before_agent`, messages `pending question` then `pending answer`. `--verify-session` exit 1, `legacy session: saved session is not complete`. |
| main | historical graph_id-only completed | preserved | readable | not measured | unsupported | idle, next `[]`, messages `historical question` then `historical answer`, thread metadata has `graph_id` and no engagement binding. `--verify-session` exit 1, `unsupported saved session: missing thread binding or verifiable saved run`. |
| main | completed search_state | preserved | readable | not measured | unsupported | idle, next `[]`, nonempty `search_state`, messages `channel question` then `channel answer`. `--verify-session` exit 1, `Quantum session API returned HTTP 404 Not Found`. |
| Quantum | quantum native empty | preserved | readable | not applicable | not applicable | idle, no checkpoint, no messages. |
| Quantum | q-SearchCheckpointMiddleware.after_model | preserved | readable | not measured | not measured | idle, next `[]`, messages `quantum question` then `quantum answer`. |
| Quantum | quantum native write | preserved | readable | not measured | not measured | interrupted, next `WorkflowMiddleware.before_agent`, messages `q` then `a`. |
| Quantum | q-OpplanCallGuardMiddleware.after_model | preserved | readable | not measured | not measured | interrupted, next `SearchCheckpointMiddleware.after_model`, messages `quantum question` then `quantum answer`. |
| Quantum | q-model | preserved | readable | not measured | not measured | interrupted, next `OpplanCallGuardMiddleware.after_model`, messages `quantum question` then `quantum answer`. |
| Quantum | q-tools | preserved | readable | not measured | not measured | interrupted, next `TimeWindowMiddleware.before_model`, messages `quantum question` then `quantum answer`. |

## Inventory

2.2.2 against Quantum reported `total=6`, `completed=3`, `empty=2`,
`pending=1`, `busy=0`, `error=0`, `malformed=0`,
`completed_with_unsupported_state=0`, `unsupported_nonempty_keys={}`,
`unsupported_empty_keys={proxy_api_key: 4}`, and
`migration_supported=false`. SHA-256
`fd352dc6bb93dac7c80ef98d1ec1ce80edc6ca46dbc8864d20646d8a43f1bed3`
matched before and after.

main against Quantum reported the same class counts.
`unsupported_empty_keys` was
`{delegation_failure_events: 4, delegation_failure_handled: 4, proxy_api_key: 4}`.
`completed_with_unsupported_state=0`. `migration_supported=false`.
SHA-256
`177db92a470a15dbb82ff6aacfa2f31c4ac0655ddf32ddbcbf60ba974ecb4eb6`
matched before and after.

Quantum against Quantum reported `total=6`, `completed=1`, `empty=1`,
`pending=4`. Unsupported keys were empty. `migration_supported=false`.
SHA-256
`d1e58ca5ff8fc2705f2c3c07a660dd3ba020a81f2b763fe7dd109560e907aac4`
matched before and after.

The current inventory has `completed_with_unsupported_state=0`. The
completed `search_state` originals remained readable.

## Limits

No resume run was made. Restore, rollback, and new-data separation were
not run. Hosted CI did not run. Stage 1 stays open after this table.
This record does not satisfy the v3.0.0 checkpoint migration gate.
