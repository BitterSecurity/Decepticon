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
| `DECEPTICON_BUILD_SLOT=/home/catow/.local/bin/with-build-slot bash scripts/dev-rust.sh +1.100 test --locked --manifest-path ../python-checkpoint-migrate/Cargo.toml --bin python_checkpoint_migrate --test python_checkpoint_migrate` | Rebased standalone package: 5 binary unit and 7 integration tests passed. |
| `DECEPTICON_BUILD_SLOT=/home/catow/.local/bin/with-build-slot bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime --lib canonical_manifest_pin_is_known_and_unsupported_stored_pin_is_not_dispatched` | Rebased runtime: 1/1 passed, preserving the original stored Work graph pin. |
| `tests/ci/verify_python_checkpoint_migrate.py -v` with isolated `PCM_ADMIN_URI`, the published v2.2.2 versions of `langgraph-checkpoint` and `langchain-core`, and captured standalone debug binary SHA-256 `738af554b807c2f049dc5bce5b1334e2a1aa18b3b2ce90672d59c5bbf1f332c9` | Rebased source: 6/6 passed in 79.635 seconds, using fresh disposable target databases for the negative cases. |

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
The checkpoint-shard preflight rerun used debug binary SHA-256
`9eefaeb257a79d8b87ef33a1bb1dde58df5bf63779a7b2514fab1ee418b92a5d`.
It rejects orphan checkpoints, writes and blobs, non-dict writes or blobs,
malformed namespace or checkpoint records, and missing referenced blobs before
creating target tables. The published v2.2.2 positive and historical-write
negative fixtures retained their previous outcomes.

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
mount and root filesystem. An intermediate image
`sha256:43767e9cb4546fb5dd5a991f457320e3ea0fcf8728e6ab40b7f3dd42529e83a6`
passed positive migration, but disposable source stores with an orphan write,
blob or checkpoint exposed silent omissions: `migrate` and `verify` succeeded
while the orphan data was absent from target rows. That image is not safe for
migration. The revised image
`sha256:6c88835810e169cbfdc5cd126c52be6edb39fbed4748c55613de3708e4903e0c`
contains helper SHA-256
`39cb26baa95b46f1f296289952d9d3ea374fe866e977c7257cb55a6078d516a4`.
It has no `psql`. With a read-only source mount and root filesystem plus a
temporary `/tmp`, the revised image migrated and separately verified the
stopped published v2.2.2 positive store: three thread rows, two checkpoint
rows, two typed blob rows and one receipt were present; all seven source file
hashes stayed unchanged. Separate orphan write, blob and checkpoint stores,
plus the v2.2.2 historical-write store, each failed before creating any public
target table. The historical-write error named the affected thread and reason.

## Unmapped Python ops and auxiliary data discovered on 2026-12-28

The earlier exact image `sha256:6c888358...` returned successful `migrate` and
`verify` for a stopped store written through the published v2.2.2 API with one
user-created assistant (two versions) and one disabled cron. Its source ops
file held 22 assistants, 23 versions and one cron. The target had zero rows in
`lgs_assistant`, `lgs_assistant_version` and `lgs_cron`, but one receipt. A
second stopped fixture with a pending run was rejected because its thread was
busy; that rejection did not establish coverage for idle user records. The
same earlier image also accepted a copied v2.2.2 store with a nonempty
`store.pckl`, despite writing zero target store rows. These were false-success
paths, not preserved data.

The new preflight accepts only the untouched 21 standard v2.2.2 system
assistant/version pairs and empty `runs`, `crons`, `store.pckl`,
`store.vectors.pckl` and `.langgraph_retry_counter.pckl`. It requires the
published seven-file inventory. It compares each default graph's UUIDv5 ID
using the published Python namespace
`6ba7b821-9dad-11d1-80b4-00c04fd430c8`, plus every field, its paired
version, and timestamp relationships. A graph name, count or
`created_by: system` label alone is insufficient: a user can edit a default
assistant. The 21 source graph IDs and UUIDv5 namespace are frozen from the
published v2.2.2 image's `/app/langgraph.json` and `langgraph_api/graph.py`;
their ordered `graph_id:assistant_id` SHA-256 is
`e9636b6638de508a7cdbf055cda74afd7e86d7c3cf3c43e99fce35a2bd823fb3`.
The source preflight does not depend on the destination runtime's changing
graph roster. The current Quantum runtime uses the same UUIDv5 namespace and
seeds these graph IDs on startup. Any custom/edited assistant, extra version, run,
cron, auxiliary value, unknown file or unknown ops collection now stops before
target writes. Verification also reruns this preflight, so an old receipt for
such a source cannot validate a missing copy.

The bounded pickle reader needed two correctness fixes for this comparison.
Published v2.2.2 pickles memoize a UUID before `BUILD` and reuse it in the
version record, and share the assistant metadata dictionary with that version.
The reader now resolves the completed UUID and updates memoized mutable
containers after writes. Without those fixes it read the version ID as an
unfinished class and its `created_by` metadata as an empty dictionary. The
strict comparison deliberately rejects records if they cannot be decoded.
It also refuses a mutable pickle object changed after a memo reference was
read: a clone-based reader cannot update values already inserted elsewhere.
A disposable protocol-4 pickle that CPython loads as a list containing a
later-modified dictionary is rejected by a focused Rust regression test. A
second protocol-2 regression loads as `{"runs": ["unmapped"]}` in CPython;
the reader rejects it instead of letting a stale outer dictionary appear to
contain an empty runs list. A mutable-object `DUP` opcode is refused for the
same reason; none of the seven official positive-store files uses it.

The debug helper SHA-256 `f7ceb1e69090e6bbac700f8eacd6e0981525b716922bb881715576c93ed4e94f`
passed the focused Rust integration tests (7/7) and isolated PostgreSQL E2E
tests (6/6). The latter included 12 new custom, edited, malformed ops and
auxiliary subcases; each used a fresh database, left zero public target tables,
and left every source file hash unchanged. An initial E2E test attempt had
seven fixture errors because the test driver, rather than its dependency-ready
fixture Python, unpickled LangChain message objects. That test code was fixed
and the full 6/6 suite passed. The official v2.2.2 positive store migrated
two readable and one empty thread and separately verified against isolated
PostgreSQL 16: three thread rows, two checkpoints, two typed blobs and one
receipt. Its seven-file inventory SHA-256 was
`b6409b11b4bb92b9a805fe0b64dfa8620baaa057e87e0e0591866bd91be0e973`.
The actual v2.2.2 custom assistant/disabled-cron source, a copy with only the
custom assistant, the pending-run source and a positive-source copy with a
user store key each failed `migrate` against its own fresh database before
creating any public table; all source hashes were unchanged. The custom
assistant/cron source ops SHA-256 was
`6d1986fb8d3df05773e60a8bb919a55f6687c72c3a78526e160664becec50258`.

After rebasing onto merged #2053, the standalone debug helper SHA-256
`738af554b807c2f049dc5bce5b1334e2a1aa18b3b2ce90672d59c5bbf1f332c9`
replayed fresh copies of the published stopped stores. The positive copy
passed `migrate` and a separate `verify` against a fresh PostgreSQL database:
3 threads, 2 checkpoints, 2 blobs, 0 writes, 1 receipt, and 0 assistant,
cron, or store rows before Quantum startup. The idle custom assistant and
disabled-cron copy returned exit 1 (`ops crons is not an empty list`) against
another fresh database with 0 public tables. All seven file hashes in each
source copy matched before and after. The published source directories were
only read for cloning.

This preflight prevents a receipt from certifying omitted data; it does not
restore custom assistants, versions, cron schedules, runs or store values.
Full upgrade qualification needs a separate conversion with source-to-target
field and ID readback for each record, assistant version order, disabled cron
state, pending-run restart and duplicate prevention, and a Quantum restart and
API readback after migration. It must keep source hashes unchanged and prove
failed conversion leaves no acknowledged target. Ordinary historical pending
writes remain separately blocked.

## Prior merge blocker and compatibility fix

The prior PR head `7e4b43cc` failed the hosted Work graph pin test: adding a
direct PostgreSQL dependency changed the generated manifest revision from
`205908fcddc10c5d2a43e98e12259c5c50a0ddf036c0e509d493708c2e22e457`
to `67155a6e2b8b7932c73dfe674b597cf76a4670a18002499f51c4bc89282b5bd8`.
Updating only the expected hash would reject existing stored Work runs. PR
[#2053](https://github.com/BitterSecurity/Decepticon/pull/2053) moved the
migrator into an independent Cargo package and merged before this PR's rebase.
The rebased tree restores `runtime/quantum-agent/Cargo.toml`, its Work graph
inventory, and its manifest byte-for-byte to main; the original pin test passed
1/1 locally. The same prior head's Python job failed an A1 system-map
assertion over the existing root changelog; the generated changelog sync is
tracked separately. Those prior hosted failures are not counted as passes for
the rebased head.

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
