# Opaque v2.2.2 checkpoint source ledger

Issue [#2034](https://github.com/BitterSecurity/Decepticon/issues/2034) remains open.
The published v2.2.2 Python writer can append duplicate system assistant
version-1 records on each restart. Its API exposes those rows, while Quantum's
`lgs_assistant_version` has a unique `(assistant_id, version)` key. The current
migrator correctly refuses duplicate seeds before target writes. This archive
tool does not change that refusal or run any agent.

`scripts/qualification/v222_opaque_ledger.py` copies exactly the seven stopped
checkpoint files as opaque bytes. It never imports or invokes a pickle decoder.
`archive` creates a private stage in the destination parent, copies and hashes
each regular file, verifies the source again, writes a canonical JSON manifest
and its SHA-256 receipt, syncs the files/directories, then publishes with Linux
`renameat2(RENAME_NOREPLACE)`. `verify` checks the exact inventory, regular
files, lengths and hashes. `export` verifies the ledger, then writes the seven
original filenames and bytes into a new destination with the recorded file
modes. Every path component is opened without following symlinks. Existing
destinations, unknown/missing files, malformed manifests and path escapes are
refused. Each candidate file is checked with Linux `O_PATH` before it is
opened for I/O, so a named FIFO or device cannot block or cause a device read.
Archived files and metadata must remain mode `0600`, and the ledger and `files`
directories mode `0700`; export restores the recorded source file mode under a
private directory. Failure cleanup is relative to the already
opened destination parent, even if its pathname changes. Keep the printed
manifest SHA-256 in an **independent** record.
An error after atomic publication, including a parent-directory sync or final
readback error, reports that the destination may already exist. Inspect and
verify that destination before retrying; a failed command does not universally
mean the destination is absent.

Example, only after stopping the v2 writer and making a separate installation
backup:

```sh
python3 scripts/qualification/v222_opaque_ledger.py archive /absolute/stopped/source /absolute/new-ledger
python3 scripts/qualification/v222_opaque_ledger.py verify /absolute/new-ledger
python3 scripts/qualification/v222_opaque_ledger.py export /absolute/new-ledger /absolute/new-export
```

This ledger preserves the source file bytes, not v3 API behavior. Its receipt
is a corruption check, not an authenticated signature: a party able to edit
the ledger can replace both files and receipt. Source quiescence is an operator
requirement; a concurrent writer can invalidate a backup despite hash rereads.
The archive does not cover home, PostgreSQL, Neo4j or optional volumes, and
it is not a full rollback. The exported files still need the right owner/mount
permissions and a previous-version readback in an independent restore. Do not
delete the original store or its independent backup after this command.

## Local measurements

The published v2.2.2 image
`sha256:dfebfd8b01cab108abd66ce83b0ba30c4fbc43d3334b53c3504021f6640811cb`
produced a disposable seed-only source. A first and second stopped restart
clone had system assistant/version counts `21/21`, `21/32` and `21/43`.
Read-only seven-file copies are retained under
`/home/catow/.local/state/storage-maintenance/receipts/decepticon-v222-duplicate-system-seeds-20261228/`.
For all three clones, `archive`, separate `verify` and `export` each exited 0;
all seven exported SHA-256 values matched the source, and the source manifests
stayed 7/7 unchanged. Manifest SHA-256 values of the three ledgers were:

| Source state | Manifest SHA-256 |
| --- | --- |
| 21/21 | `61a36f8397093682b828f218ea8b390b289d700cfe24337f6b60d6d0c15734cb` |
| 21/32 | `16f4ef53c7494863237a6f0c2610aff08458ec7999e95a3ee07090fe72e8e3d8` |
| 21/43 | `9d2b2dfee21a35bb93e0d5b940555f07c6ebc56b81b6466a0920f92233f4b522` |

Synthetic local unit tests cover exact byte/mode export, unknown/missing
entries, source and parent symlinks, traversal, corruption, destination
collision, a rehashed manifest with an escaping member name, and a named FIFO
at source/archive paths. The FIFO case exits 1 within a two-second test limit
without publishing a destination. An archive chmod to `0644` is refused, and
a renamed output parent still has its private failed stage removed. Injected
postpublication sync and readback failures report the existing destination.
Ledger directory and metadata permission changes are also refused. The 13
focused tests exercise archive mechanics, not safe migration or old-binary
recovery. `make ci-lint` exited 0. At exact source head `5b3f9596`,
the same fast test lane with bounded parallelism,
`uv run --extra mcp pytest -n 4 -q -m 'not slow'`, exited 0:
7,253 passed, 15 skipped, six subtests passed in 83.32 seconds. A subsequent
test import cleanup was followed by the same bounded lane: 7,253 passed,
15 skipped, six subtests passed in 100.37 seconds. The default
`-n auto` lane under concurrent host load had timeouts described below.
`make ci-test` had 7,249 passed, 15 skipped and four unrelated subprocess
time-outs under full parallel load (one release script at 10 seconds, three
fresh Python processes at 30 seconds). Those exact four tests passed together
without parallel workers (4/4, 20.79 seconds). An earlier full-suite attempt
had 7,252 passed, 15 skipped and one 30-second import time-out. Neither full
parallel run was a clean pass.
