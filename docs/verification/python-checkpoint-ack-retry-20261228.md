# Disposable checkpoint acknowledgment retry qualification

This record tracks issue #1254 after the late acknowledgment failure measured
in #2076. It is a Linux qualification of synthetic, stopped v2.2.2 source
assemblies. It does not qualify full rollback, a published v3 release, a real
user installation, or model/agent work. The official original backup and the
A–F clones from #2076 were not changed.

## Source and target boundary

The retained A `one-start-baseline` archive under
`/tmp/decepticon-rollback-latea-20261228/backups/one-start-baseline` supplied
each new, unique G–Q clone. Each clone had its own `dcrollbacklate*` Compose
project, four volumes, and private home. The source is the published-v2-writer
one-start LangGraph store assembled with the otherwise official v2.2.2 backup;
it is not an ordinary published installation. The migration launcher/image
pair used in G/H/J is the historical source-built `auth-78b5c383` candidate,
not a current-main or immutable release artifact.

The launcher `migrate` command copies into the Quantum target, and the target
receipt can be committed before the atomic `.migrations.json` acknowledgment.
The recovered target must be verified against the stopped source before a
Migrated acknowledgment is written. No target copy should run on that retry.

| Clone | Measured state and action | Result |
| --- | --- | --- |
| G | Yes wrote target receipt 1; parent directory mode 0500 rejected atomic ack. Restore write permission, retry Yes. | Retry exit 0, Migrated ack. Target counts 3 threads / 4 checkpoints / 16 blobs / 1 receipt unchanged; source seven hashes unchanged. Raw `pg_dump` hashes differed only because its random `\restrict` token changed, so those raw hashes are not row-integrity evidence. |
| H | Same late ack failure, then historical launcher retry No. | No exited 0 and wrote Declined while receipt 1 and migrated rows remained. Source hashes unchanged. This is an actual false-safe acknowledgment. Later WIP Yes verified receipt and replaced Declined; tampered receipt SHA refused with ack/source unchanged. |
| J | Same late ack failure, then WIP verified Yes retry. | Exit 0. Normalized data-only `pg_dump` SHA and sorted row digests for all 14 public tables matched before/after; source seven hashes unchanged. |
| K | Persisted Declined ack with an empty, newly created Quantum DB and no migration receipt. | Noninteractive `decepticon migrate` exited 0 without a prompt; the receipt table remained absent. This is a normal fresh-target control. |
| L | Fresh source and an existing **empty** Quantum DB (`public` tables 0), choose No. | Initial WIP incorrectly refused on DB existence. After checking public tables, No exited 0, wrote Declined, left target tables 0 and source hashes unchanged. |
| M | Fresh source and a receipt-negative target with one synthetic public table, choose No. | WIP refused with exit 1; ack remained `{}`, table and source unchanged. With a historical Declined ack instead, the pre-provenance WIP startup gate returned nil. The revised gate returns an ambiguous-target error and preserves the ack and source. |
| N | Fresh source and **absent** Quantum DB, choose No. | Pre-provenance WIP exited 0, wrote Declined, and left the target DB absent. Creating a DB at No time would change existing behavior. |
| O | Fresh source and absent Quantum DB, choose No with provisional single-file provenance; then create a synthetic fresh DB and table. | No exited 0 and left DB absent. Subsequent `RequirePythonCheckpointDecision` accepted the same-cluster first target creation, with unchanged ack/source hashes. This is launcher-gate evidence, not an actual Quantum app first run. |
| P | Two real launchers: hold one Yes prompt; run a second migrate and then start; complete the first Yes. | Second migrate refused on the migration lock, and start refused at the source gate **after** `RunAll` recorded `telemetry-hold`. The first process then wrote Migrated from its stale ack snapshot and erased that unrelated acknowledgment. Target reached 3 threads / 4 checkpoints / 16 blobs / 1 receipt; source SHA7 was unchanged. This is a measured cross-process ack loss. |
| Q | Same two-launcher/start barrier after locking all ack writers and startup preparation. | Second migrate and start both exited 1 at the held lock; ack remained `{}` and no service started at the barrier. First Yes exited 0 with Migrated ack and the same 3 / 4 / 16 / 1 target counts; source SHA7 stayed unchanged. The historical image pairing makes this a local diagnostic, not a current-main image qualification. |

G/H/J/P/Q logs and target digests, K/L/M/N/O TTY records, source SHA manifests
and probe output are retained in `/tmp/decepticon-ack-retry-20261228/`. G–Q
PostgreSQL containers and networks were stopped without removing their
volumes. Temporary Go probe test files were removed after the actual function
calls; the retained M and O logs contain their exit results. Sensitive `.env`
values and raw database rows are not included here.

## Rebased #2084 paired-image replay (2026-12-28)

After #2086 merged to main `30c70fdff`, #2084 was rebased to
`8e7d3b1c73699dd7dc0b15345eff7ec35b6880a6`. Its Dockerfile, Rust runtime,
Python migrator, and packaged skills Git trees exactly match those at the
locally built #2086 source `aa91f1c9f`. The reused local image ID is
`sha256:39dd45fe807576f1a4b042ec9e06c64ab2a4ff8b504070d4b38b42944f3a8896`;
it was tagged only locally as `ghcr.io/bittersecurity/decepticon-quantum-agent:ack-8e7d3b1c7`.
The exact rebased launcher built with that diagnostic version has SHA-256
`544efc8849fafb1a9088dd80461956d57a2b713d9bc8f11929d3db29f11891d5`.
This pairs local source and image inputs, not an immutable published RC.

Six new disposable restores from the verified one-start archive used private
`dcrollbackack*28` projects and volumes. Docker's default address pools were
exhausted; after comparing existing Docker subnets and host routes, a single
temporary network `dcrollbackack2084_replay` used `10.248.0.0/24`. Only these
clones' Compose override files referenced that external network. The archived
source and other projects were not edited.

| Replay | Exact-source observation |
| --- | --- |
| H/J | Initial Yes committed 3 threads, 4 checkpoints, 16 blobs and 1 receipt, then exited 1 at `.migrations-*.tmp: permission denied`. The new lock file had been created before making home mode 0500. Ack stayed `{}` and all seven source hashes matched. After restoring home mode 0700, No exited 1 on existing target tables with ack unchanged. Yes exited 0 after verification, wrote Migrated and kept the normalized data-only target dump SHA `799fa4f2cb1ca498ca0e98b5051fb885f375cead1566ca319e8b4c2845d14a75` and source SHA7 unchanged; counts remained 3/4/16/1. |
| L | Precreated empty Quantum DB, No exited 0 and recorded Declined; target DB remained present. |
| M | Marker-negative Quantum DB with one `preserved_sentinel=59` table, No exited 1, ack remained `{}`, sentinel stayed 59. |
| N | Absent Quantum DB, No exited 0 and recorded Declined; DB remained absent. |
| O | Absent DB, No exited 0; after a new DB/table was created on the same storage, a live Go call to `RequirePythonCheckpointDecision` passed and sentinel 61 was readable. This measures the launcher gate, not a Quantum app startup. |
| Q | First real launcher held the Yes prompt and lock. Second `migrate` and `start` both exited 1 at the lock, ack stayed `{}`, and no service was running at the barrier. First Yes exited 0; target counts were 3/4/16/1 and source SHA7 still matched. |

The seven source file hashes matched the baseline in all six clones. Raw PTY
logs, ack checks, normalized target dumps and source manifests are retained as
`2084-*` in `/tmp/decepticon-ack-retry-20261228/`. These synthetic Linux
checks do not qualify a real user installation, Windows or macOS storage,
physical power loss, old Work pin, optional stores, or full v3 rollback.
After replay, the six disposable Compose projects were brought down without
`--volumes`: 24 named data volumes and all receipts remain for review. The
temporary external network was removed; no other network or volume was removed.

## Stopped custom PostgreSQL storage

The first #2084 draft refused a stopped user Compose override before invoking
the #2080 configured-storage guard. A disposable Docker test reproduced the
failure for a matching bind-mounted Postgres container and a Declined ack:
`cannot infer Quantum target absence while user Compose override ... is
stopped`. The revised preflight renders the configured storage and inspects an
existing container or storage without starting it. When state exists, marker
inspection uses #2080's checked `ensurePostgres` to restart only the matching
Compose container. The same Docker test passed for stopped matching bind and
external-volume containers; sentinel rows 59 and 61 remained readable after
restart. A direct bind configured in the base Compose file, with no override
and no default Docker volume, is also detected. A source-missing direct-bind
target with a synthetic receipt table is refused by the startup decision gate
after the stopped Postgres container is safely restarted. PostgreSQL-owned
mode-0700 bind directories are treated as existing/unknown state rather than absent.
This exercises the internal startup decision gate, not a packaged
launcher or macOS Docker Desktop. A changed mount/configuration and an
unverifiable storage topology still fail closed. A fresh install with a
configured bind path that has not been created fails closed before Docker
can create it implicitly; the operator must create and review the intended
directory, as required by #2080's storage guard. A symlink bind is refused.
A fresh, empty external
volume may be started for marker inspection before ordinary authentication;
that ordering is not qualified as a fresh-install success path.

The first hosted macOS launcher job for this PR failed a marker-policy unit
test because its synthetic missing-source case still called the real Docker
volume probe, and the runner had no container runtime. The test now explicitly
stubs source-volume absence while exercising marker and target policy. The
focused corrected test passed locally. At exact code head `8159c7ef`, hosted
launcher jobs on macOS, Ubuntu, and Windows passed, as did the required CI OK
status. A later documentation-only head requires its own status check; these
jobs do not qualify the current-main paired image or macOS Docker Desktop.

## Acknowledgment directory sync

The acknowledgment writer already synced the staged JSON file before an
atomic rename. [Linux `fsync(2)`](https://man7.org/linux/man-pages/man2/fsync.2.html)
states that this does not necessarily persist the directory entry. The new
Unix path opens and syncs the parent directory after rename. If that sync
fails, the writer returns an error and keeps its in-memory decisions equal
to the replacement already visible in the current process. The next
invocation reloads the file under the migration lock and must still verify
the target receipt before accepting a migrated decision. A focused injected
post-rename sync failure test passed locally: it checked the error, both
visible JSON decisions, matching in-memory state, and a successful retry.
At the rebased worktree, `go test -count=1 ./internal/migrate ./cmd` passed
both affected packages. `go test -count=1 ./...` passed all 16 test packages,
and `go vet ./...` exited 0. A Windows amd64 test executable cross-compiled
and ran the focused post-rename failure/retry test natively with exit 0.
The Windows binary was removed after the result was captured.
The affected package also cross-compiled for macOS arm64; no native macOS
filesystem sync result was measured.

Windows keeps its existing staged-file sync and rename. This flow has no
documented parent-directory `fsync` equivalent on Windows, so survival of the
replacement name after power loss remains unqualified. Unix unit tests and a
successful `Sync` syscall are not a physical power-cut test on any filesystem.
A native Windows amd64 diagnostic opened a disposable directory and called
Go `File.Sync`; it returned `Access is denied`. The executable and temporary
directory were removed. [Microsoft's `MoveFileExW` documentation](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-movefileexw)
describes `MOVEFILE_WRITE_THROUGH`, but its explicit flush guarantee names
copy-and-delete moves. That documentation and a successful native rename
would not establish power-cut survival for this same-volume replacement.
Go 1.25.8 implements `os.Rename` on Windows with
`MoveFileExW(MOVEFILE_REPLACE_EXISTING)` without `MOVEFILE_WRITE_THROUGH`.

## Unresolved recovery states

An old Declined acknowledgment with a nonempty target and no receipt can mean
either normal fresh Quantum use or a failed copy before the receipt was
written. Historical states lack a distinguishing provenance marker. The WIP
gate refuses that ambiguous state without altering either store and directs
the operator to preserve both stores for review. Issue #1254 remains open.

The new Declined provenance records PostgreSQL's `system_identifier`, target
DB OID or `absent`, and a digest of the configured Compose volume name or bind
source in the **same atomic ack file replacement** as the decision. Restoring
the same PostgreSQL data archive to L and O produced the *same* system
identifier in different Docker volumes; the Compose storage digest distinguishes
them after #2080's configured-storage validation. An `absent` target that is later
created on the same cluster remains ambiguous if an older helper directly
writes partial migrated rows without a prewrite intent marker. Full
pre-receipt crash recovery and physical power-loss durability are not
established here. A live actor replacing the same volume name or bind
directory after the storage preflight also lies outside this measured boundary.
