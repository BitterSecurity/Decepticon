# Python checkpoint migration receipt

Measured on 2026-12-27 from `origin/main` `55871d737d5026311b67aa52b0cf9576b0931855`.
This checks the Rust migration helper with stopped synthetic and published
v2.2.2 Python stores against isolated PostgreSQL 16 databases. It does not
qualify an upgrade release.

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
| `bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime --bin python_checkpoint_migrate --test python_checkpoint_migrate` | 1 binary unit test and 7 integration tests passed. |
| `tests/ci/verify_python_checkpoint_migrate.py -v` with `PCM_ADMIN_URI` set to the isolated database and the captured binary selected via `CARGO_TARGET_DIR` | 4 passed in 50.206 s with no `psql` on the helper's PATH. |

The PostgreSQL test used a disposable `postgres:16-alpine` container on a
loopback port. A disposable Python environment supplied
`langgraph-checkpoint` and `langchain-core`. The test driver used the `psql`
client from the PostgreSQL image; the migration helper ran without `psql` on
its PATH. No existing Decepticon volume or user database was read.

The tests verified a missing receipt, an altered auxiliary source file, a
changed and deleted typed blob, a deleted checkpoint, and a deleted thread.
They verified the complete target before any launcher acknowledgment file was
written. An added Quantum thread did not invalidate the receipt. Removing the
receipt makes verification fail while leaving the target records available
for inspection.

An initial test attempt selected a shared Cargo binary overwritten by a
different worktree. Its `verify` command was absent and the run failed. This
was a local artifact selection failure. The direct PostgreSQL client rerun
used the binary with SHA-256
`d3383899b9f8e13ad3251d5075ee18a53c98f2a4266cd132b3d9ec6eba5b436b`.
The latest rerun selected a copied debug binary with SHA-256
`5ecd1ec87f4b3325a4f29b2fc49783b9829c2b7c2419af9b36eed5b9c20c182e`.
A first latest-binary E2E attempt failed one busy-database assertion because
the test checked 0.4 seconds after starting its Docker-backed holder process,
before it had connected. The test now waits for `pg_stat_activity` to show the
holder; the full rerun passed.

The published v2.2.2 image
`ghcr.io/bittersecurity/decepticon-langgraph@sha256:dfebfd8b01cab108abd66ce83b0ba30c4fbc43d3334b53c3504021f6640811cb`
generated a stopped positive store with two readable
threads and one empty thread. Its checkpoint namespace maps use
`collections.defaultdict(dict)`, and its ops pickle contains 16- and 17-byte
UUID integers. A strict default-dict factory allowlist and bounded signed
integer decoder were needed to read that store. A copied debug binary migrated
all three threads to a fresh isolated PostgreSQL database, wrote one receipt,
and passed a separate `verify`; all seven source file SHA-256 hashes matched
before and after. A second v2.2.2 store with a historical pending write was
rejected before any public target table was created. The error named its
thread ID and `unverified pending writes` reason.

The first exact Quantum image lacked `psql`, as expected, but a read-only
source bind mount appeared in its own `/proc` mount list and was wrongly
classified as a live writer. The revised image stopped treating mount
presence alone as writer evidence. A disposable synthetic store then passed
`migrate` and a separate `verify` inside that image with a read-only source
mount and root filesystem. The final image
`sha256:43767e9cb4546fb5dd5a991f457320e3ea0fcf8728e6ab40b7f3dd42529e83a6`
contains helper SHA-256
`36f420008a61be937487664881bf00e70850917ee7d6d683a14f2812e017d8b0`.
It has no `psql`. With a read-only source mount and root filesystem plus a
temporary `/tmp`, the final image passed synthetic `migrate` and a separate
`verify` in a fresh database. It also passed both commands against the stopped
published v2.2.2 positive store in another fresh database: three thread rows,
two checkpoint rows, two typed blob rows and one receipt were present, and all
seven source file hashes stayed unchanged. Against the v2.2.2 historical-write
store in a third fresh database, it refused migration before creating any
public table, naming the affected thread and `unverified pending writes`.

## Limits

The receipt requires the original Python store to remain available. A crash
before receipt insertion leaves a partial target that must be inspected. The
helper never deletes that target. The launcher must call `verify` before it
trusts a migrated acknowledgment; that wiring is a separate change. In a
one-shot container, the helper's `/proc` scan cannot see writers in another
PID namespace. Source hash checks detect changed bytes, but do not prove that
the legacy container stopped. The launcher must confirm that separately.
The scan checks another visible process's working directory; merely seeing a
read-only source mount is not evidence of a writer.
The target database session check is also a point-in-time check; the launcher
must keep the Quantum target stopped until migration and verification finish.
This test does not prove a native Windows launcher upgrade, a real user volume
upgrade, or normal checkpoint resume.

A stopped store written by the published v2.2.2 image exposed a supported-flow
gap: two consecutive thread state updates left a pending `messages` write under
the first checkpoint. Its payload appeared in the second checkpoint's typed
`messages` blob, and the Python API reported an idle latest state with no next
task. The helper currently rejects any thread containing a pending write,
including this completed history. A later checkpoint's parent ID alone does
not establish that every earlier write reached the later state for arbitrary
channels or reducers. The rejection is deliberate until that correspondence
can be verified; this receipt change must not be interpreted as qualifying
ordinary multi-update v2.2.2 conversations for migration.
The v2.2.2 saver retains writes attached to older checkpoint IDs. Preserving
historical checkpoint replay or forks would require copying and verifying those
writes as well as the later checkpoint blobs.
The `migrate` error names affected thread IDs and reasons without writing the
target; `inspect` remains a file hash inventory and does not classify threads.
