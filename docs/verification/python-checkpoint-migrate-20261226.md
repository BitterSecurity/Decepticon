# Python checkpoint migrate verification

Measured on 2026-12-26 KST in an Ubuntu cloud worktree. The branch started
from `origin/main` `31e1c4d0385c532736f496774f99a4c030c0283b`. The new
binary is `runtime/quantum-agent/src/bin/python_checkpoint_migrate.rs`.

The command copies a stopped Python `.langgraph_api` store into a new empty
Quantum Postgres database. It keeps the original thread ID and checkpoint
ID. It leaves the source directory unchanged. Resume stays unsupported.
Default Compose was not switched. GOAL condition 1 stays unmet. The v3
checkpoint-migration gate stays Open.

No local model ran. No model request was made. Default Compose was not
started. Real user data was not used. `QUANTUM_AGENT_DEV_STATE` was unset
during the Quantum read.

## Host

```text
Linux x86_64
published image ghcr.io/bittersecurity/decepticon-langgraph:2.2.2
digest sha256:dfebfd8b01cab108abd66ce83b0ba30c4fbc43d3334b53c3504021f6640811cb
2.2.2 versions langgraph-api 0.10.0, langgraph-runtime-inmem 0.30.0
current-main versions langgraph-api 0.16.6, langgraph-runtime-inmem 0.36.9
PostgreSQL in disposable container pcm-pg on 127.0.0.1:55434
```

The disposable Postgres is not the default Compose project.

## Fixtures

Published 2.2.2 wrote `/tmp/pcm-live/lg222-data`. Current-main Python wrote
`/tmp/pcm-live/main-run/.langgraph_api`. Each store has one idle thread.
`POST /threads` used `metadata.graph_id=decepticon`. `POST /threads/{id}/state`
used `as_node` `SearchRuntimeMiddleware.after_model`, messages
`fixture question` and `fixture answer`, and `search_state`
`{"query":"fixture search"}`. After the Python processes stopped, both
threads were idle with next `[]`.

| Source | Thread ID | Checkpoint ID |
| --- | --- | --- |
| published 2.2.2 | `01a2b1a4-f8ef-7772-8bf8-a97a14513680` | `1f2010d4-fbe3-65c6-8000-d34db3a4417e` |
| current-main | `01a2b1a4-f903-75b0-8782-6714571558f2` | `1f2010d4-fc13-69b4-8000-cecd8568ff41` |

## Local checks

| Command | Result |
| --- | --- |
| `scripts/dev-rust.sh +1.100 fmt --all -- --check` | Exit 0. |
| `scripts/dev-rust.sh +1.100 build --locked --bin python_checkpoint_migrate --bin server --bin legacy_checkpoint_audit --bin quantum_checkpoint_backup` | Built the Linux binaries. |
| `scripts/dev-rust.sh +1.100 clippy --locked --bin python_checkpoint_migrate -- -D warnings` | Exit 0. |
| `scripts/dev-rust.sh +1.100 test --locked --test python_checkpoint_migrate` | 5 tests passed. |
| `python3 -m py_compile tests/ci/verify_python_checkpoint_migrate.py` | Exit 0. |
| `uv run ruff check tests/ci/verify_python_checkpoint_migrate.py` | All checks passed. |
| `PCM_ADMIN_URI=postgresql://pcm@127.0.0.1:55434/postgres PYTHON_CHECKPOINT_MIGRATE_PYTHON=/tmp/pcm-impl-wt/.venv/bin/python python3 -B tests/ci/verify_python_checkpoint_migrate.py -v` | 2 tests passed. |
| `uv run pytest packages/decepticon/tests/unit/architecture/test_a1_system_map.py -q` | 4 passed. |
| `git diff --check` | Exit 0. |

Hosted CI was not scored. GitHub Actions cannot run under the account
billing limit. Do not treat an unfinished hosted run as a pass.

## Product path

Stopped-source hashes before migrate:

```text
6562c25eae3ae7060b7fd19ffc84262ff44bbb827155184494eb042b03fe2442  2.2.2 .langgraph_checkpoint.1.pckl
0ad429db1fa79e6c4f117dfe9176dc29a2fb12e823e024c6bb8f52de3a250e33  2.2.2 .langgraph_ops.pckl
c640d6e4d66a607cb3bbd4bdf4056d7667fcd101093cf7a46f535fd987bd4e85  current-main .langgraph_checkpoint.1.pckl
752389e246733253d7acdd1f098822206881ff996f0b5947886b1aa000578e23  current-main .langgraph_ops.pckl
```

```text
python_checkpoint_migrate inspect /tmp/pcm-live/lg222-data
exit 0
printed file names, byte sizes, and SHA-256
did not print fixture question or fixture search

python_checkpoint_migrate inspect /tmp/pcm-live/main-run/.langgraph_api
exit 0
```

Inspect left those hashes unchanged.

```text
CREATE DATABASE dst_quantum_222
CREATE DATABASE dst_quantum_main
python_checkpoint_migrate migrate /tmp/pcm-live/lg222-data postgresql://…/dst_quantum_222
migrated database dst_quantum_222
migrated-readable 1
empty-written 0
unsupported 0
SOURCE not modified
default Compose not switched
resume remains unsupported

python_checkpoint_migrate migrate /tmp/pcm-live/main-run/.langgraph_api postgresql://…/dst_quantum_main
migrated database dst_quantum_main
migrated-readable 1
```

Source hashes after migrate matched the stopped-source hashes. Postgres
stored the original thread IDs and checkpoint IDs. Blob channels were
`messages` and `search_state`, both `msgpack`.

Quantum `server` started on each migrated database with `DATABASE_URI`,
`QUANTUM_AGENT_CLUSTER=false`, `DECEPTICON_PLUGINS=standard`,
`DECEPTICON_QUANTUM_MODEL_ROUTE_MODE=direct`,
`DECEPTICON_QUANTUM_MODEL_BASE_URL=http://127.0.0.1:9/v1`, a nonempty dummy
key file, and `DECEPTICON_FORCED_MODEL=test-only-model`. Port 9 had no
listener. Logs printed `persistence="postgres"`.

```text
GET http://127.0.0.1:12030/threads/01a2b1a4-f8ef-7772-8bf8-a97a14513680/state
checkpoint_id 1f2010d4-fbe3-65c6-8000-d34db3a4417e
messages fixture question, fixture answer
search_state {"query":"fixture search"}
next []

GET http://127.0.0.1:12031/threads/01a2b1a4-f903-75b0-8782-6714571558f2/state
checkpoint_id 1f2010d4-fc13-69b4-8000-cecd8568ff41
messages fixture question, fixture answer
search_state {"query":"fixture search"}
next []
```

The original Python stores were started again. Python
`GET /threads/{id}/state` returned the same checkpoint IDs, messages, and
`search_state`. Restarting Python rewrote `.langgraph_ops.pckl`. That rewrite
came from the Python process, not from migrate.

## Separation and refusals

`POST /threads` on Quantum `127.0.0.1:12030` created thread
`01a2b1ac-f25a-71fd-af54-ef0d79436343`. The 2.2.2 pickle store still listed
only `01a2b1a4-f8ef-7772-8bf8-a97a14513680`.

While published 2.2.2 and current-main Python were running:

```text
python_checkpoint_migrate migrate /tmp/pcm-live/lg222-data postgresql://…/dst_live_222
python_checkpoint_migrate: SOURCE is live; stop writers first
exit 1

python_checkpoint_migrate migrate /tmp/pcm-live/main-run/.langgraph_api postgresql://…/dst_live_main
python_checkpoint_migrate: SOURCE is live; stop writers first
exit 1
```

The refused target databases stayed empty.

```text
python_checkpoint_migrate migrate STOPPED_COPY postgresql://…/dst_live_refuse
python_checkpoint_migrate: target database already has tables; migrate only into an empty database
exit 1

python_checkpoint_migrate migrate STOPPED_COPY postgresql://…/dst_busy_pcm
python_checkpoint_migrate: target database has another session; stop writers first
exit 1
```

`POST /threads/{id}/state` on the migrated 2.2.2 Quantum thread kept the
thread ID and wrote a new checkpoint ID
`1f2010e8-74c7-6711-8002-28c41c151971`. That write is a transcript fork.
It is not this unit. The pass read of original checkpoint
`1f2010d4-fbe3-65c6-8000-d34db3a4417e` was recorded before that POST.

```text
quantum_checkpoint_backup restore /tmp/pcm-live/lg222-data postgresql://…/dst_live_222
quantum_checkpoint_backup: No such file or directory (os error 2)
exit 1
```

Backup restore does not read a Python pickle store.

`decepticon migrate` is absent from the launcher command table.
`legacy_checkpoint_audit` of each Python API against its Quantum server
exited 0 and printed `migration_supported: false`. Current-main still listed
empty `delegation_failure_events` and `delegation_failure_handled`.

## Limits

Default Compose was not started. No model ran. Resume of a migrated thread
was not measured. `docs/v3-parity.md` still keeps Python checkpoint
migration Open.
