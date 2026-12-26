# Checkpoint preservation, read, and resume

Measured on 2026-12-26 KST from live `origin/main`
`8959edaefc67add2b4f6fd7af5e7bc9273187f77`. The isolated worktree HEAD
matched that SHA. Binaries were rebuilt from that SHA with
`scripts/dev-rust.sh +1.100 build --locked --bin legacy_checkpoint_audit --bin server`.
The earlier record measured binaries from `c370c5aa` and `bd87ef9f`.
That earlier measurement is not current-main proof. Since `bd87ef9f`,
`runtime/quantum-agent/src/bin/server.rs` changed, and
`python_checkpoint_migrate` and `quantum_checkpoint_backup` landed.

An independent remesure deleted the post-resume leftovers, wrote fresh
fixtures, and repeated preservation, read, inventory, `--verify-session`,
and resume. The table below uses that remesure. Thread IDs and timestamps
change on recreation, so the decision number is match versus mismatch on
the same live set.

Copied binary SHA-256:

```text
legacy_checkpoint_audit 2c78819c42cfea086068653aea0c0c19c2b2bdeeb041ff5e87d97a1b71228264
server 483fe7749006f9d3eb11a065c73114eeeb540e4536d16a0bfa405fd71dade240
```

Published `ghcr.io/bittersecurity/decepticon-langgraph:2.2.2` and
`:latest` still shared image digest
`sha256:dfebfd8b01cab108abd66ce83b0ba30c4fbc43d3334b53c3504021f6640811cb`.
That image is the preserved original. It ran `decepticon 2.2.2`,
`langgraph-api 0.10.0`, `langgraph 1.2.17`, and
`langgraph-runtime-inmem 0.30.0` on `127.0.0.1:2024`. The current main
source API ran `decepticon 0.0.0`, `langgraph-api 0.16.6`,
`langgraph 1.2.17`, and `langgraph-runtime-inmem 0.36.9` on
`127.0.0.1:2026`. Quantum main ran as an in-memory server on
`127.0.0.1:2025` with `DECEPTICON_PLUGINS=standard` and a dummy unused
model route `http://127.0.0.1:9/v1`. Quantum `/info` reported version
`0.0.1` and `langgraph_py_version` `1.2.24`. The Quantum log printed
`persistence="memory"` and `graphs=22`. No local model ran. Port 9 had
no listener.

Each source held six fixture threads. The fixtures were written with
`POST /threads/{id}/state`, not a model run. Completed Python writes
used `as_node` `SearchRuntimeMiddleware.after_model`. Bound completed
fixtures set matching `engagement_name`, `workspace_path`, and
`assistantId` in thread metadata. After the write, GET state returned
matching `engagement_name` and `workspace_path`. GET state did not
return `assistantId` in values. Thread metadata still held
`assistantId`. Reads used `GET /threads/{id}/state`. The preservation
hash is the SHA-256 of the sorted `{thread, state}` pairs, serialized as
compact JSON with sorted keys.

## Commands

```text
scripts/dev-rust.sh +1.100 build --locked --bin legacy_checkpoint_audit --bin server
legacy_checkpoint_audit http://127.0.0.1:2024 http://127.0.0.1:2025
legacy_checkpoint_audit http://127.0.0.1:2026 http://127.0.0.1:2025
legacy_checkpoint_audit http://127.0.0.1:2025 http://127.0.0.1:2025
legacy_checkpoint_audit <legacy> http://127.0.0.1:2025 --verify-session <uuid>
POST /threads/{id}/runs
GET /threads/{id}/runs/{run_id}/join
```

The inventory commands exited 0. `--verify-session` reads a saved
session. It does not resume a run. Every Python `--verify-session` call
exited 1. Quantum `--verify-session` against the same origin exited 1
with `session verification requires distinct origins`.

Resume was attempted after the preservation hash and inventory.
`POST /threads/{id}/runs` sent a new user message. A started run that
later ends in `error` is not successful resume.

## Cell values

Table cells use `preserved`, `readable`, `unsupported`,
`not verified`, and `not applicable`. `preserved` means the source hash
matched before and after inventory, and the original still read.
`readable` means `GET` state still returned the fixture messages or the
empty state. Empty resume on the source runtime is `not applicable`,
because there is no conversation to resume. Empty Python resume on
Quantum is `unsupported`. Source-runtime resume of a nonempty
conversation is `not verified`. Python-to-Quantum resume is
`unsupported`. Quantum native resume is `not verified`.

## Support table

| source version | combination | preserve original | read original | resume on source runtime | resume on Quantum | evidence |
|---|---|---|---|---|---|---|
| 2.2.2 | empty unscoped | preserved | readable | not applicable | unsupported | idle, no checkpoint, empty values, no messages. `--verify-session` exit 1, `legacy session: saved session identity mismatch`. Quantum `POST /threads/{id}/runs` HTTP 404, `Thread or assistant not found.` |
| 2.2.2 | empty bound | preserved | readable | not applicable | unsupported | idle, no checkpoint, empty values, no messages. `--verify-session` exit 1, `legacy session: saved session identity mismatch`. Quantum `POST /threads/{id}/runs` HTTP 404. |
| 2.2.2 | completed bound | preserved | readable | not verified | unsupported | idle, next `[]`, checkpoint present, messages `fixture question` then `fixture answer`. `--verify-session` exit 1, `Quantum session API returned HTTP 404 Not Found`. Source `POST /threads/{id}/runs` HTTP 200, run `error`, join `Cannot read OPPLAN: No engagement workspace is set`. Original messages still read. Quantum run HTTP 404. |
| 2.2.2 | pending update | preserved | readable | not verified | unsupported | interrupted, next `WorkflowMiddleware.before_agent`, messages `pending question` then `pending answer`. `--verify-session` exit 1, `legacy session: saved session is not complete`. Source run `error`, same OPPLAN workspace message. Original messages still read. Quantum run HTTP 404. |
| 2.2.2 | historical graph_id-only completed | preserved | readable | not verified | unsupported | idle, next `[]`, messages `historical question` then `historical answer`, thread metadata has `graph_id` and no engagement binding. `--verify-session` exit 1, `unsupported saved session: missing thread binding or verifiable saved run`. Source run `error`, `LLM proxy unreachable`. Original messages still read. Quantum run HTTP 404. |
| 2.2.2 | completed search_state | preserved | readable | not verified | unsupported | idle, next `[]`, nonempty `search_state`, messages `channel question` then `channel answer`. `--verify-session` exit 1, `Quantum session API returned HTTP 404 Not Found`. Source run `error`, `SearchSession` JSON type error. Original messages still read. Quantum run HTTP 404. |
| main | empty unscoped | preserved | readable | not applicable | unsupported | idle, no checkpoint, empty values, no messages. `--verify-session` exit 1, `legacy session: saved session identity mismatch`. Quantum `POST /threads/{id}/runs` HTTP 404. |
| main | empty bound | preserved | readable | not applicable | unsupported | idle, no checkpoint, empty values, no messages. `--verify-session` exit 1, `legacy session: saved session identity mismatch`. Quantum `POST /threads/{id}/runs` HTTP 404. |
| main | completed bound | preserved | readable | not verified | unsupported | idle, next `[]`, checkpoint present, messages `fixture question` then `fixture answer`. `--verify-session` exit 1, `Quantum session API returned HTTP 404 Not Found`. Source run `error`, `Cannot read OPPLAN: No engagement workspace is set`. Original messages still read. Quantum run HTTP 404. |
| main | pending update | preserved | readable | not verified | unsupported | interrupted, next `WorkflowMiddleware.before_agent`, messages `pending question` then `pending answer`. `--verify-session` exit 1, `legacy session: saved session is not complete`. Source run `error`, same OPPLAN workspace message. Original messages still read. Quantum run HTTP 404. |
| main | historical graph_id-only completed | preserved | readable | not verified | unsupported | idle, next `[]`, messages `historical question` then `historical answer`, thread metadata has `graph_id` and no engagement binding. `--verify-session` exit 1, `unsupported saved session: missing thread binding or verifiable saved run`. Source run `error`, OpenShell package missing. Original messages still read. Quantum run HTTP 404. |
| main | completed search_state | preserved | readable | not verified | unsupported | idle, next `[]`, nonempty `search_state`, messages `channel question` then `channel answer`. `--verify-session` exit 1, `Quantum session API returned HTTP 404 Not Found`. Source run `error`, `SearchSession` JSON type error. Original messages still read. Quantum run HTTP 404. |
| Quantum | quantum native empty | preserved | readable | not applicable | not applicable | idle, no checkpoint, no messages. |
| Quantum | q-SearchCheckpointMiddleware.after_model | preserved | readable | not verified | not verified | idle, next `[]`, messages `quantum question` then `quantum answer`. Native `POST /threads/{id}/runs` HTTP 200, run `error`, join `Connection error.` Original messages still read. |
| Quantum | quantum native write | preserved | readable | not verified | not verified | interrupted, next `WorkflowMiddleware.before_agent`, messages `q` then `a`. Native run `error`, `Connection error.` Original messages still read. |
| Quantum | q-OpplanCallGuardMiddleware.after_model | preserved | readable | not verified | not verified | interrupted, next `SearchCheckpointMiddleware.after_model`, messages `quantum question` then `quantum answer`. Native run `error`, `Connection error.` Original messages still read. |
| Quantum | q-model | preserved | readable | not verified | not verified | interrupted, next `OpplanCallGuardMiddleware.after_model`, messages `quantum question` then `quantum answer`. Native run `error`, `Connection error.` Original messages still read. |
| Quantum | q-tools | preserved | readable | not verified | not verified | interrupted, next `TimeWindowMiddleware.before_model`, messages `quantum question` then `quantum answer`. Native run `error`, `Connection error.` Original messages still read. |

## Inventory

2.2.2 against Quantum reported `total=6`, `completed=3`, `empty=2`,
`pending=1`, `busy=0`, `error=0`, `malformed=0`,
`completed_with_unsupported_state=0`, `unsupported_nonempty_keys={}`,
`unsupported_empty_keys={}`, and `migration_supported=false`. SHA-256
`5b30d5be6978a2c1e6dc56696cb692603a31e2092a26fcab4dd350a4fb7580a9`
matched before and after.

main against Quantum reported the same class counts.
`unsupported_empty_keys` was
`{delegation_failure_events: 4, delegation_failure_handled: 4}`.
`completed_with_unsupported_state=0`. `migration_supported=false`.
SHA-256
`07b13192afaa7289b488c1d0efcf5337d84a6b29eb56915d96d4a668b95da20c`
matched before and after.

Quantum against Quantum reported `total=6`, `completed=1`, `empty=1`,
`pending=4`. Unsupported keys were empty. `migration_supported=false`.
SHA-256
`c7841c7283075bc15356faf2a8226ded255b7b8fb6cd7feb6c8873cc3a51452e`
matched before and after.

The live Quantum `decepticon` state schema includes `proxy_api_key` and
`search_state`. It does not include `delegation_failure_events` or
`delegation_failure_handled`. Fresh Python writes stored empty
`proxy_api_key` `""`. Main writes also stored empty
`delegation_failure_events` `{}` and `delegation_failure_handled` `{}`.
The earlier record listed empty `proxy_api_key` as unsupported. This
remeasurement does not. The completed `search_state` originals remained
readable.

`legacy_checkpoint_audit http://127.0.0.1:2024 http://127.0.0.1:9`
exited 1 and printed `Quantum assistant search API request failed`.
That failed inventory left the post-resume hashes unchanged.

## Resume

Python-to-Quantum resume is unsupported. Quantum `GET /threads/{id}`
and `POST /threads/{id}/runs` for every Python fixture ID returned
HTTP 404 with `Thread or assistant not found.` The Python originals
still read after those 404s.

Source-runtime resume of a nonempty conversation started a run and
then ended in `error`. Original fixture messages remained readable.
The run also appended the probe user message, so the preservation hash
changed after resume. After resume the hashes were:

```text
2.2.2  c81cb49fe62823020f4255f08d35d62003da3d2c768ae8007dd530b70f897ba5
main   c831f565a9d5d5f3bce06d14964271b2a460e6200d3ba8479b0a43294998622e
Quantum 4598d92b614a00e2f98aa587f66cade95073aa6d4d405e25b9d732aa270153a3
```

Successful source-runtime resume was not verified. No model request
completed. Two 2.2.2 polls still showed `running` at 25 seconds. Join
later returned the OPPLAN error. The later run GET showed `error`.

2.2.2 source join errors:

- empty unscoped and empty bound: `LLM proxy unreachable`
- completed bound and pending update: `Cannot read OPPLAN: No engagement workspace is set`
- historical graph_id-only: `LLM proxy unreachable`
- completed search_state: `SearchSession` JSON type error

main source join errors:

- empty unscoped, empty bound, and historical graph_id-only: OpenShell package missing
- completed bound and pending update: `Cannot read OPPLAN: No engagement workspace is set`
- completed search_state: `SearchSession` JSON type error

Quantum native resume started a run and then ended in `error` with
`Connection error.` Original fixture messages remained readable.
Successful Quantum native resume was not verified.

A new run on an empty thread is not conversation resume. Those empty
source rows stay `not applicable`. Those empty POSTs still started a
run and ended in `error`. Successful resume count was 0 of 30 attempts.

## Limits

Restore, rollback, and new-data separation were not run. Stage 1 stays
open after this table. This record does not satisfy the v3.0.0
checkpoint migration gate. `migration_supported` printed `false`.
Do not treat that field as true.

Hosted CI is recorded on the pull request after it runs. GitHub
Actions may be unavailable under the account billing limit. Do not
treat an unfinished hosted run as a pass.
