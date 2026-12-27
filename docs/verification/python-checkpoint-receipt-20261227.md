# Python checkpoint migration receipt

Measured on 2026-12-27 from `origin/main` `17a60fedf7e5e072585e89d682fa5cb2e6c6e9c5`.
This checks the Rust migration helper with a stopped synthetic Python store and
an isolated PostgreSQL 16 container. It does not qualify an upgrade release.

`python_checkpoint_migrate migrate SOURCE TARGET` now records source file names,
sizes and SHA-256 hashes inside the target database after it reads back each
migrated thread and original checkpoint. The checkpoint comparison includes
metadata, parent ID and typed channel values. No message text is printed in the
receipt. `python_checkpoint_migrate verify SOURCE TARGET` requires that receipt,
the same source files, and the recorded target data. It allows additional
Quantum records made after migration.

## Local checks

| Check | Result |
| --- | --- |
| `bash scripts/dev-rust.sh --focused check -p decepticon-quantum-runtime --bin python_checkpoint_migrate` | Exit 0. |
| `bash scripts/dev-rust.sh --focused build -p decepticon-quantum-runtime --bin python_checkpoint_migrate` | Exit 0. |
| `bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime --test python_checkpoint_migrate` | 6 passed. |
| `tests/ci/verify_python_checkpoint_migrate.py -v` with `PCM_ADMIN_URI` set to the isolated database and the captured binary selected via `CARGO_TARGET_DIR` | 4 passed in 30.087 s. |

The PostgreSQL test used a disposable `postgres:16-alpine` container on a
loopback port. A disposable Python environment supplied
`langgraph-checkpoint` and `langchain-core`. The `psql` client ran from the
same PostgreSQL image. No existing Decepticon volume or user database was read.

The tests verified a missing receipt, an altered auxiliary source file, a
changed and deleted typed blob, a deleted checkpoint, and a deleted thread.
They verified the complete target before any launcher acknowledgment file was
written. An added Quantum thread did not invalidate the receipt. Removing the
receipt makes verification fail while leaving the target records available
for inspection.

An initial test attempt selected a shared Cargo binary overwritten by a
different worktree. Its `verify` command was absent and the run failed. This
was a local artifact selection failure. The corrected run used the binary with SHA-256
`a65e2e9abc4aff9fc2fc0477cf0947b0a749a7c47cc84b0478901edce0dd280b`.

## Limits

The receipt requires the original Python store to remain available. A crash
before receipt insertion leaves a partial target that must be inspected. The
helper never deletes that target. The launcher must call `verify` before it
trusts a migrated acknowledgment; that wiring is a separate change. This test
does not prove a native Windows launcher upgrade, a live v2.2.2 data migration,
or normal checkpoint resume.
