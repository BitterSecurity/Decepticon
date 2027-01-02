# Document preservation before storage changes

A source archive must preserve each path and its original bytes. Distinct paths
can carry identical content. Treat Markdown as untrusted data. Keep origin,
revision, licensing and review records separate from derived content. Retain
the original revision even if a derived representation changes. A checksum
can detect accidental changes but cannot establish provenance or approval.

## Offline source archive

The offline tool lives in `crates/skillogy`. Its `src/snapshot/` module handles
original files only. The Cargo package and binary retain the name
`document-archive` for existing recovery scripts.
The numbered migrations and database schema retain their original names.
The tool copies committed SKILL.md paths and bytes at HEAD into a separate PostgreSQL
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
The client compares paths, modes and full object IDs from two Git listings.
It checks the bytes read for each blob with `git hash-object --stdin`
before staging them. This requires a trusted Git executable and object store.
It detects inconsistent reads without writing Git objects or running content
filters. It does not authenticate the repository or its authors.

Use a trusted psql executable. The receipt is not a signature. A mismatch requires investigation and recovery from a trusted copy.
Preserve the Git repository separately for commit history and licensing.
Archive data is unencrypted at the application layer. Apply storage access,
retention and backup controls appropriate for the source repository.

## Optional source identity

Two checkouts can share a Git commit. To distinguish an archive's intended
origin, assign each source a stable, non-secret UUID in a separate trusted
inventory. Keep the inventory and licensing records with the recovery plan.
The tool never infers a repository URL, user name or checkout path.

After backing up the database, the archive owner may apply
`psql -X -v ON_ERROR_STOP=1 -f migrations/document-archive/002.sql` once
after 001. The change adds a nullable column and needs a table lock.
Existing snapshots retain an unknown source. Use the same lowercase,
nonzero UUID on the first write and each subsequent check. For example,

```sh
document-archive store --source-id "$SOURCE_ID"
document-archive verify --source-id "$SOURCE_ID"
```

The first write records the label in the same transaction as the originals.
A labeled retry or verification fails if the column or label is missing or
the label differs. A retry cannot assign an origin to an old snapshot.
A labeled success prints `Source ID matched` after verifying the
database acknowledgment. Without the option, the original commands still
verify content only, including on a database with 001 alone.

The label is visible in process arguments and potentially database logs.
It records the writer's assertion. It cannot authenticate a repository,
grant access, or establish redistribution rights. Maintain separate roles
and databases for independent access boundaries.

## Copies shared across repositories

Use a separate database for each access boundary. Within one boundary, two
repositories may share an identical commit. A curator can record that fact
without replacing the first source or storing another copy of the files.

After backing up the archive, the owner may apply
`migrations/document-archive/003.sql` once after 002. This adds a unique
constraint on the snapshot header (requiring a table lock) and an empty
`document_archive.source_copies` table. It does not infer origins or backfill
labels. Leave an unlabeled snapshot unlabeled. Existing commands do not
require 003.

Grant a separate curator role the verifier privileges above, plus SELECT and
INSERT on `document_archive.source_copies`. Grant SELECT on that table to
verifiers who may inspect copy associations. Keep INSERT on that table out
of normal writer grants. Recheck any schema-wide default privileges.
Neither operation requires UPDATE or DELETE.

From a trusted checkout of the shared commit, supply the initial source
UUID and a different, independently assigned UUID for the copy:

```sh
document-archive record-copy --source-id "$SOURCE_ID" --copy-id "$COPY_ID"
document-archive verify-copy --source-id "$SOURCE_ID" --copy-id "$COPY_ID"
```

Both commands compare the full file inventory and require a receipt for the
commit, document count and both UUIDs. A mismatch rolls back a new association.
A retry leaves the original timestamp unchanged. Ordinary `verify --source-id`
still requires the initial source. An association states only that a curator
observed matching content. It does not verify authorship, transfer review
decisions or grant publication rights. Keep independent license and review
records for each repository.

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
