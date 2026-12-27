# Launcher checkpoint target preservation

Measured on 2026-12-27 from `origin/main` `765378296fa02d0c843be632bc2d4f42d3cc25d0`.
This record covers the launcher target cleanup path. It does not qualify a v3 release.

## Failure before the change

In a disposable PostgreSQL 16 container, an existing `decepticon_quantum`
database held an empty `public.existing_record` table. The old launcher
accepted that database and deleted the table. The isolated test reported:

```text
existing database accepted; migration must refuse it
existing empty table was deleted
```

The cause was the launcher's row-count check followed by `DROP SCHEMA public
CASCADE`. Its failed-copy path could also drop the whole database or schema.
The Rust migrator already rejects a target with public tables. The launcher
therefore has no reason to clear an existing target.

## Verification after the change

Run this opt-in test from `clients/launcher` with Docker available:

```text
DECEPTICON_DATA_GUARD_ISOLATED=YES go test ./internal/migrate -run '^TestPythonCheckpointFailurePreservesTargetAndSource$' -count=1 -v
```

The test starts its own disposable PostgreSQL 16 container on a Docker-assigned
loopback port. It creates a stopped synthetic Python store, pauses a failing
migrator, writes a synthetic row to the new target, then lets the migrator fail.
It checks the row, both source files, retry refusal, and preservation of an
existing empty table. The test removes only the container it started.

```text
TestPythonCheckpointFailurePreservesTargetAndSource PASS (3.21s)
go test ./internal/migrate ./cmd PASS
```

The launcher now refuses any existing `decepticon_quantum` database and keeps
a newly created target after a failed migration. An operator must inspect a
partial target before deciding how to retry. This test uses a failing shell
migrator. It does not prove successful Rust migration, checkpoint resume,
acknowledgment write recovery, or a same-volume v2.2.2 upgrade. Those remain
release gates in `docs/v3-parity.md` and issue #2034.
