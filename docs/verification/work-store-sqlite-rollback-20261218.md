# Desktop WorkStore SQLite rollback rehearsal

On 2026-12-18, the schema v3 `work_server` reopened a restored pre-upgrade
SQLite snapshot and recovered the work, first message, two pending intake
turns, and unsent draft. It also saved a subsequent draft revision that
survived a restart. Starting that same executable against the schema v4
index exited with `UnsupportedSchema(4)` before opening an HTTP listener.

The rehearsal used synthetic data in a temporary home on Linux x86_64 with
ext4, Rust 1.100.1, and Python 3.14.8 with SQLite 3.53.4 for the offline copy
and integrity checks. Both services used authenticated loopback HTTP. The
current service reported that model intake was unconfigured.

## Builds

Run `scripts/dev-rust.sh +1.100 build --locked --bin work_server` from each
source worktree. Save a copy of the development binary from
`$(scripts/dev-rust.sh --print-target-dir)/debug/work_server` after each
build because the worktrees share a Cargo target directory.

| WorkStore schema | Source commit | SHA-256 of the tested executable |
| --- | --- | --- |
| v3 | `9f41568652a09c76c520e4e87e52f8900c153cdf`, the parent of the v4 introduction | `542fa3221f9dd159d20ba07576feaf450201d08eabcfd25fa84c3d6423d8a235` |
| v4 | `77df1319fd403791ddbd2ebf077b09631c7c77f9`, remote `main` at rehearsal start | `901fba2e83d7653c6086c595ad00757fa5ee75242be78182e5b09f76656cfc46` |

## Procedure and observations

1. Start the v3 executable with `--home <temporary-home> --port 0`, with no
   model configuration in its environment. Send 32 random bytes on stdin
   and close it. Use the returned loopback port and send the lowercase hex
   form of those bytes in the `x-decepticon-work-auth` header. Create work
   via `POST /v1/works` with a `request_id` and `first_message`, provision it
   with `POST /v1/works/{id}/provision`, and append an intake turn via
   `POST /v1/works/{id}/intake-turns` with a `request_id` and `content`. Save
   a draft through `PUT /v1/works/{id}/draft` using the work ID, draft content,
   request ID, and initial revision 0. Read the work, `/first-message`,
   `/intake-turns`, and `/draft` from `GET /v1/works/{id}` and its subroutes.
   Page intake with `after_sequence` to capture both pending turns.
2. Stop the service and wait for exit. Use Python's `sqlite3.Connection.backup`
   with a read-only source connection to copy `state/engagements/index.sqlite`
   into a standalone snapshot outside the temporary home. Confirm
   `PRAGMA user_version` is 3, `PRAGMA integrity_check` returns `ok`, and
   `PRAGMA foreign_key_check` returns no rows. Record the snapshot digest.
3. With the service stopped, move the original index and any SQLite sidecars
   aside and copy the snapshot into place. Start the v4 executable with the
   same temporary home and read the four responses again. They matched the
   v3 responses. Create a second work to distinguish writes made after the
   snapshot, then stop the service. The index was now schema 4 with two works.
4. Try the v3 executable against that schema v4 index. It exited 1 with
   `UnsupportedSchema(4)`, printed no port, and left the index at schema 4
   with both works and passing integrity and foreign-key checks.
5. While stopped, archive the v4 index and any sidecars together and restore
   a fresh copy of the untouched v3 snapshot at the original index path.
   Start v3 and compare the same four API responses to the baseline. The
   original records matched. The v4-only work returned HTTP 404 on v3 and
   was still present in the archived v4 index. Edit the draft at revision 1,
   restart v3, and confirm revision 2 persisted. The active index stayed at
   schema 3, both indexes passed integrity and foreign-key checks, and the
   standalone v3 snapshot digest was unchanged.

Five complete runs passed. Restoring the pre-upgrade snapshot returns the
active index to that point in time. Preserve the stopped newer index and its
sidecars separately if it contains later writes that need to be recovered.
The evidence covers a stopped desktop SQLite index on Linux. Workspace files,
native desktop packaging, and Python/PostgreSQL checkpoint rollback require
separate qualification under [#1254](https://github.com/BitterSecurity/Decepticon/issues/1254).

## Additional local checks

- `scripts/dev-rust.sh +1.100 fmt --all --check` passed.
- The focused `v3_` test run under the shell's `umask 0002` passed one test
  and failed the other at work provisioning with `UnsafePath` for the
  group-writable temporary home. With `umask 077`,
  `scripts/dev-rust.sh +1.100 test --locked --test work_store` passed all 20
  tests, including both v3 cases.
