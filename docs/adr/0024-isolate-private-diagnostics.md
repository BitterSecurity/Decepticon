# 0024. Isolate private diagnostics in offline data utilities

- **Status** — Proposed
- **Date** — 2027-01-02

## Context

The database backup command previously copied PostgreSQL errors to the
terminal. Even a missing database can reveal a local socket path and the
database name. The document archive already replaced errors from Git with
a fixed description. Both utilities read binary output that must survive
unchanged on success.

## Decision

Use an unpublished, dependency-free [privacy library](../../crates/privacy/src/lib.rs)
for non-interactive child processes that need no standard input. The caller
supplies the command and a static failure label. The library returns the
original bytes on success. Failure reports the label with an exit status
or an operating system error kind. No child diagnostics are forwarded.

## Consequences

Both utilities share the same disclosure rule. A user may need to inspect
the database separately for the underlying cause of a failure. The library
does not validate successful output. Callers still own the arguments,
output parsers and checks before publication. Streaming input, SQL
transactions and receipt verification stay with their existing owners.
No archive format, public package or user path changes.

## Alternatives considered

Filtering specific error strings would depend on locale, tool version
and data shape. Two private implementations would leave the original
difference in disclosure policy in place.
