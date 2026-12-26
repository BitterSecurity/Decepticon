# Quantum checkpoint backup verification

Measured on 2026-12-26 KST in an Ubuntu cloud worktree. The branch started
from `origin/main` `6c6d52a099f25518cd550b35d0f7e2d13d444234`. The new
binary is `runtime/quantum-agent/src/bin/quantum_checkpoint_backup.rs`.

The command snapshots a stopped Quantum Postgres database and restores that
snapshot into a new empty database. It does not restore LangGraph
`langgraph_data`, WorkStore, leftover volumes, workspace files, or live
runtime state. Stage 1 stays open.

No local model ran. No model request was made. Default Compose was not
started. Real user data was not used. `QUANTUM_AGENT_DEV_STATE` was unset
during the product path.

## Host

```text
Linux x86_64
PostgreSQL 17.12 in disposable container qckpt-pg on 127.0.0.1:55432
pg_dump 17.12
debug binary SHA-256 6489c5abb81a90e2419ab208b86b7c70a712ebccdbfd39b9e80f9f9ce03285f1
```

The disposable container is not the default Compose project. Only
`qckpt-pg` was running.

## Local checks

| Command | Result |
| --- | --- |
| `scripts/dev-rust.sh +1.100 fmt --all` | Exit 0. |
| `scripts/dev-rust.sh +1.100 build --locked --bin quantum_checkpoint_backup --bin server --bin workspace_backup` | Built the Linux binaries. |
| `scripts/dev-rust.sh +1.100 clippy --locked --bin quantum_checkpoint_backup -- -D warnings` | Exit 0. |
| `python3 -m py_compile tests/ci/verify_quantum_checkpoint_backup.py` | Exit 0. |
| `uv run ruff check tests/ci/verify_quantum_checkpoint_backup.py` | All checks passed. |
| `uv run ruff format --check .` | After formatting the driver, 1056 files already formatted. |
| `QCKPT_ADMIN_URI=postgresql://…@127.0.0.1:55432/postgres python3 -B tests/ci/verify_quantum_checkpoint_backup.py -v` | 2 tests passed. |
| `git diff --check` | Run before commit. |

The first hosted `CI / Python (lint + typecheck + test)` run failed because
`ruff format --check` wanted to reformat the driver. After that format, the
local `ruff format --check .` passed. The next hosted Python job failed
because `docs/architecture/system-map.md` omitted the new binary. The map
now lists `quantum_checkpoint_backup`. Later hosted results are recorded on
the pull request. Do not treat an unfinished hosted run as a pass.

## Product path

The source database was empty `src_quantum`. `dst_quantum` and
`roll_quantum` did not exist until restore. The Quantum `server` started
with `DATABASE_URI` pointing at the named database,
`QUANTUM_AGENT_CLUSTER=false`, `DECEPTICON_PLUGINS=standard`,
`DECEPTICON_QUANTUM_MODEL_ROUTE_MODE=direct`,
`DECEPTICON_QUANTUM_MODEL_BASE_URL=http://127.0.0.1:9/v1`, a nonempty dummy
key file, and `DECEPTICON_FORCED_MODEL=test-only-model`. Port 9 had no
listener. The source log printed `persistence="postgres"`.

Fixture setup, not restore:

```text
POST /threads  {"metadata":{"graph_id":"decepticon"}}
thread 01a2b0c8-29da-7146-8597-0bee9e9dd50f
POST /threads/{id}/state  synthetic quantum question / synthetic quantum answer
GET /threads/{id}/state checkpoint_id 1f200eb9-e687-6d49-8000-a94355cf3f89
GET /threads/{id}/history listed that same checkpoint_id
```

A thread without `graph_id` still returns `Thread has no graph ID` on
`POST /threads/{id}/state`. That earlier probe is setup evidence, not
restore.

While the source server was still running:

```text
quantum_checkpoint_backup backup $SRC /tmp/qckpt-ubuntu/snap-live
exit 1
quantum_checkpoint_backup: source database has another session; stop writers first
```

After stop:

```text
quantum_checkpoint_backup backup $SRC /tmp/qckpt-ubuntu/snap
backup complete: /tmp/qckpt-ubuntu/snap
quantum_checkpoint_backup inspect /tmp/qckpt-ubuntu/snap
{"status":"verified","format_version":1,"source_database":"src_quantum","dump_bytes":31405,"tables":13}
quantum_checkpoint_backup validate $SRC /tmp/qckpt-ubuntu/snap
validate complete: source matches snapshot content digest
```

`inspect` printed no message text. Two custom-format dumps of the unchanged
source were not byte-equal:

```text
dump_a a673debb44b3ff786a13324e18a2236328ab71570720d68fae5b368cd7980c26
dump_b 74d14353ccf02999793a8f3ca7a7fa4bd3f4f81f9dcff0deec7f16c9ad4e43d1
dump_hashes_equal False
```

`validate` still succeeded against the second snapshot because it compares
the content digest, not a second dump file hash. The content digest was
`5fead7909524d8ed79c60387ef04932e84aee923b21fafb246e4170a321cbcf0`.

Restore into empty `dst_quantum`:

```text
CREATE DATABASE dst_quantum
quantum_checkpoint_backup restore /tmp/qckpt-ubuntu/snap $DST
restored database dst_quantum
session checkpoints restored from /tmp/qckpt-ubuntu/snap
Not restored: LangGraph langgraph_data, WorkStore, leftover volumes, workspace files, live runtime state
```

The destination server started on `dst_quantum`. `GET` of the original
thread returned the same `checkpoint_id` and the same two messages.
History still listed that id.

A later bound thread `01a2b0c8-449f-7036-b5b5-fcbeaa0f5b1f` was written on
`dst_quantum`. After that write, `src_quantum` still returned the original
thread and original `checkpoint_id`. `GET` of the later thread on
`src_quantum` returned 404.

Rollback restored the pre-new-thread snapshot into empty `roll_quantum`.
The rolled-back server returned the original thread and `checkpoint_id`.
The later thread was absent. `GET` of that later id returned 404.

`src_quantum`, `dst_quantum`, and `roll_quantum` all remained present after
restore. The source database was not dropped.

## Break attempts

| Attempt | Observed result |
| --- | --- |
| Restore onto `dst_quantum` after it already had Quantum tables | Exit 1. `target database already has tables; restore only into an empty database` |
| Restore while a `psql` session held empty `busy_quantum` | Exit 1. `target database has another session; stop writers first` |
| `backup` onto an existing snapshot directory | Exit 1. `snapshot destination already exists` |
| `inspect` after appending a byte to the dump | Exit 1. `snapshot dump does not match the manifest` |
| `validate` after updating `lgs_thread` on the stopped source | Exit 1. `source content digest does not match the snapshot` |
| `restore` of the snapshot onto populated `src_quantum` | Exit 1. Target already has tables. Source database stayed. |
| `backup` with a `mysql://` URI | Exit 1. Expected a Postgres URI. |
| `workspace_backup restore` of the Quantum snapshot directory | Exit 1. `backup must contain workspace/ and manifest.json` |
| Restore into a database that does not exist | Exit 1. Postgres reported that `missing_quantum` does not exist. |
| `restore` with no target URI | Exit 2. Usage error. |
| `inspect` with an extra operand | Exit 2. Usage error. |
| `inspect` with `QUANTUM_AGENT_DEV_STATE` set | Exit 0. Inspect still verified the snapshot. Dev-state is not the product store. |
| Restore the original snapshot into empty `extra_quantum` after the source row was mutated | Restore succeeded. `extra_quantum` still held thread `01a2b0c8-29da-7146-8597-0bee9e9dd50f` and checkpoint `1f200eb9-e687-6d49-8000-a94355cf3f89`. |

`strings` on the binary found no `--clean` argument. The restore path calls
`pg_restore` with `--dbname`, `--no-owner`, and `--exit-on-error`.

Launcher `clients/launcher/cmd` still has no `restore`, `rollback`, or
`backup` command. This unit is the offline binary.

## Limits

LangGraph `langgraph_data`, WorkStore `index.sqlite`, leftover
`quantum_postgres_data`, in-memory Quantum state, live or nonempty restore,
in-place rollback, Python-to-Quantum migration, launcher restore commands,
default Compose volume restore, and model resume of a restored thread stay
unsupported. One Quantum database restore does not complete Stage 1.
`GOAL.md` still says a single file backup does not satisfy the goal.
