# Host work-index schema migration — 2026-12-16

This PR advances the host-owned SQLite work index from the unversioned schema
created by #1380 to schema version 1. `WorkStore::open` serializes the
migration with `BEGIN IMMEDIATE`, verifies table shapes, and checks foreign
keys before commit. Existing work IDs and first messages survive migration.
Previously `interviewing` rows have no verified paths and move to
`NeedsAttention`; they are never assumed safe. New rows receive a private
owner nonce for the later filesystem publisher. Unknown future schema versions
are rejected without rewriting them.

This change only migrates metadata. It does not create work directories,
publish a path, start OpenShell, or move a work into `Interviewing`.

## Local verification

- `bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime --test work_store`: 11 passed, including v0 rows/messages/foreign keys, concurrent first open, and future-schema rejection.
- `bash scripts/dev-rust.sh --focused clippy -p decepticon-quantum-runtime --lib --tests -- -D warnings`: passed.
- `bash scripts/dev-rust.sh fmt --all -- --check` and `git diff --check`: passed.

These Linux local checks do not establish Windows ACL/reparse safety, single
service writer ownership, crash durability after power loss, or live OpenShell
isolation. Filesystem publication and the host state transition remain separate
follow-up PRs.
