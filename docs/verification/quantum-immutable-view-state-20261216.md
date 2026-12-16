# Quantum immutable artifact-view publication state

## Contract

The PostgreSQL row introduced in PR #1441 remains the workspace-wide head.
This follow-up replaces its registry-only CAS entry point with
`begin_publication`. The transaction advances the registry head and records
the operation key, validated manifest of supplied views, digest and pending intent
together. A second mutation is rejected while a publication is pending.
`read_pending` returns the current pending registry, manifest and operation key
after a restart. An exact operation-key retry can resume only that revision.
After ready, it returns `AlreadyReady`; once a newer head exists, the old
operation is rejected instead of returning a historical registry as current.

The opt-in `PreparedViews` adapter writes only to revision-specific paths
under each workspace's `.decepticon-artifact-views/` using the admitted OpenShell
`put_immutable` operation, then downloads every file and compares its bytes.
`publish_and_mark_ready` checks the downloaded bytes before its private
`mark_ready` transaction can advance the pointer; the transaction requires
the exact manifest digest and current head revision. `read_ready` returns the registry and
manifest from one ready revision. A failed or interrupted publication leaves
the intent pending so a later caller can retry it; it cannot start the next
mutation from a stale ready snapshot. Same-UID Bash can alter workspace files,
so future consumers must verify every file's bytes against the PostgreSQL
manifest on each logical read and fail closed on mismatch.

The mutable fixed paths remain non-authoritative. No production mutator,
`inspect_artifacts`, `read_file`, `ls`, `glob`, `grep`, specialist handoff,
OPPLAN restore or CLI flow is switched in this PR. #1436 remains open. A
future cutover must discover and reconcile all legacy checkpoint/file
candidates and switch all managed reads and writes together; `#1432` plan
namespace control is a separate dependency. No local file lock or agent-writable
marker is used as a fencing authority.

## Verification

The PostgreSQL test exercises import, pending intent, a blocked second
mutation, exact retry, wrong digest rejection, ready idempotency, old replay
rejection and concurrent writers on two database connections. The adapter
test checks readback bytes and rejects corrupted data. Existing Python
`put_immutable` tests cover create-only filesystem behavior. The local shared
build slot deferred the focused Rust check with exit 75 because Windows C:
had 0.5 GiB free (5 GiB required), while WSL had 746.8 GiB free. Exact-head
hosted PostgreSQL results and any limitations will be linked in the PR.
