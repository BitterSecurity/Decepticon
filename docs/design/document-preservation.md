# Document preservation before storage changes

A source archive must preserve each path and its original bytes. Distinct paths
can carry identical content. Treat Markdown as untrusted data. Keep origin,
revision, licensing and review records separate from derived content. Retain
the original revision even if a derived representation changes. A checksum
can detect accidental changes but cannot establish provenance or approval.

## Local PostgreSQL 17 restore drill

Run `bash tests/qualification/archive/check.sh` from a Git checkout as a
non-root user with Rust 1.100 and PostgreSQL 17 server and client binaries
on PATH. It uses a private temporary Unix socket, clears inherited PostgreSQL
settings and removes its temporary data on normal exit. No existing database
or credentials are required. The Rust file is a standalone test fixture.

The reference contains committed SKILL.md paths and raw blobs at HEAD plus
three synthetic cases for duplicate content, invalid UTF-8, CRLF, NUL and
empty input. The drill compares both the original and restored tables against
the reference. It also requires a checksum violation and a missing-row mismatch
in the disposable restore. A failed comparison command is not a mismatch.

This test covers document bytes only. It does not verify a running catalog,
graph edges, permissions, search quality or database cutover. Keep existing
storage and Python compatibility until these have independent evidence.
Do not use the fixture tables as production migrations.

## Repository boundaries

Keep Python compatibility under packages/ and qualification fixtures under
tests/. Group product libraries under crates/ when adopting a Cargo workspace.
Keep independent test and benchmark manifests outside the product workspace.
Check package ownership, lockfile resolution, release paths and CI filters
before moving any manifest. Put historical conversions under migrations/ and
keep them separate from server startup. Leave databases owned by third-party
software on their own migration schedules and roles.
