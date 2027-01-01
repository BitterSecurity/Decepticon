# Document preservation before storage changes

A source archive must preserve each path and its original bytes. Distinct paths
can carry identical content. Treat Markdown as untrusted data. Keep origin,
revision, licensing and review records separate from derived content. Retain
the original revision even if a derived representation changes. A checksum
can detect accidental changes but cannot establish provenance or approval.

## Offline source archive

The root Cargo workspace contains a standalone `document-archive` binary.
It copies committed SKILL.md paths and bytes at HEAD into a separate PostgreSQL
schema. Uncommitted edits are excluded. It neither interprets Markdown nor
queries or updates any server catalog. No server process starts this tool.

For a trusted local checkout, build with Rust 1.100 using
`cargo build --locked -p document-archive`. The binary needs Git and psql 17
on PATH. Choose an approved database for these potentially sensitive originals.
Set PGDATABASE explicitly and use normal libpq authentication. Keep secrets
out of command arguments and connection logs. Use a restricted database owner
for the one-time `psql -X -v ON_ERROR_STOP=1 -f migrations/document-archive/001.sql`.
The archive client suppresses psql diagnostics because they can contain private
row values. Check the exit status and the verification receipt. Restrict access
to PostgreSQL logs separately, since server diagnostics may still include data.

Grant the backup writer USAGE on document_archive and SELECT and INSERT on
its tables. Grant the verifier USAGE and SELECT only. Both need CONNECT and
TEMPORARY on the database for transaction-local staging. A session that
forbids temporary DDL cannot run this check. Neither role needs schema
ownership, updates, deletes, or access to application tables.

Run `target/debug/document-archive store` from the checkout. A retry compares
the complete snapshot at the same commit and fails if a row is missing,
added or changed. It never fills gaps in a previous snapshot. Verify after
a database restore with `target/debug/document-archive verify` from the
same commit. Verification compares the stored paths and bytes to the Git
objects. Both commands require a successful psql exit and an exact post-commit
receipt for the checked revision and document count. Missing or unexpected
output means the result is unconfirmed. After a lost connection, verify the
same revision before drawing conclusions about whether it was stored.
Use a trusted psql executable. The receipt is not a signature. A mismatch requires investigation and recovery from a trusted copy.
Preserve the Git repository separately for commit history and licensing.
Archive data is unencrypted at the application layer. Apply storage access,
retention and backup controls appropriate for the source repository.

## Local PostgreSQL 17 restore drill

Run `bash tests/qualification/archive/check.sh` from a Git checkout as a
non-root user with Rust 1.100 and PostgreSQL 17 server and client binaries
on PATH. It uses a private temporary Unix socket, clears inherited PostgreSQL
settings and removes its temporary data on normal exit. No existing database
or credentials are required. The independent reference fixture uses rustc directly.

The reference contains committed SKILL.md paths and raw blobs at HEAD plus
three synthetic cases for duplicate content, invalid UTF-8, CRLF, NUL and
empty input. The drill compares both the original and restored tables against
the reference. It also requires a checksum violation and a missing-row mismatch
in the disposable restore. A failed comparison command is not a mismatch.
The same drill exercises the workspace binary with restricted roles, retries,
a failed transaction after the header insert, and a separate restore.

This test covers document bytes only. It does not verify a running catalog,
graph edges, permissions, search quality or database cutover. Keep existing
storage and Python compatibility until these have independent evidence.
Do not use the fixture tables as production migrations.

## Repository boundaries

Keep Python compatibility under packages/ and qualification fixtures under
tests/. Add product crates under crates/ with explicit workspace membership.
Keep independent test and benchmark manifests outside the product workspace.
Check package ownership, lockfile resolution, release paths and CI filters
before moving any manifest. Put historical conversions under migrations/ and
keep them separate from server startup. Leave databases owned by third-party
software on their own migration schedules and roles.

Run `python3 tests/qualification/test_workspace.py -v` from a checkout with
Rust 1.100 active. It asks Cargo about each tracked manifest without fetching
dependencies. It checks membership and one tracked lockfile per workspace
root. Stage new manifests and lockfiles before checking. Metadata alone does
not verify dependency resolution. Run the locked tests for each changed
workspace separately.
