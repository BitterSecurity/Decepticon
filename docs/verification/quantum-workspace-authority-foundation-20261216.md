# Quantum workspace artifact authority foundation

## Boundary

One engagement workspace can have several Quantum thread IDs because `/new`
starts another thread without changing the workspace. The protected checkpoint
`artifact_registry` is therefore a thread projection, not a workspace-wide
authority. A create/commit in one thread cannot safely derive its next revision
from another thread's checkpoint.

This PR introduces `artifact::workspace_authority`, backed by Decepticon-owned
PostgreSQL tables. Its key comprises an explicitly supplied installation ID,
engagement ID and normalized non-root `/workspace/...` path. OpenShell sandbox IDs,
policy hashes, binding generations and thread IDs must not be part of that key.
Callers still need to validate the current sandbox binding and authorization on
each access. No production artifact tool calls this authority yet.

## Migration contract

The caller supplies **every** checkpoint and legacy file registry candidate
with a distinct source identifier. `Inventory::reconcile` validates each
registry and accepts only equal domain histories after decoding.
Different histories, duplicate source identifiers and empty inventories fail.
`Authority::import` inserts the reconciled registry only if the durable row is
absent; an existing different row fails rather than being overwritten. The
import records the source identifiers and rejects a later import with a
different source list. Operators must not treat an incomplete
candidate list as a completed migration. There is no automatic import or
production switch in this PR.

`compare_and_swap` locks the workspace row in a PostgreSQL transaction. It
checks a previously committed operation key before the expected revision, so
an exact retry returns its original revision and registry. Reusing the key with
different content fails. A fresh operation with a stale revision fails. A
missing row is rejected; `connect` also rejects an empty database URI. Current
production tools do not call this API, including in DB-less development. Registry
JSON is stored as text so artifact `IndexMap` ordering survives PostgreSQL
round trips. This is a registry transaction only; it does not yet make mutable
workspace files or publication atomic.

## Follow-up required to resolve #1436

1. Discover and inventory all checkpoint/file candidates for each workspace;
   present any divergence for explicit reconciliation before import.
2. Route create, edit, commit, specialist return, inspect and publication
   through the workspace authority. The checkpoint becomes a projection.
3. Persist publication intent before writing mutable views, fence stale
   publishers and recover after every crash boundary. Exercise `/new`, two
   server instances, retry, restart and rotating sandbox bindings.

## Verification

The focused unit tests cover key normalization and inventory divergence.
The [Rust CI job](https://github.com/BitterSecurity/Decepticon/actions/runs/49752647878)
at `7df14c51` provisioned PostgreSQL 16 and ran
`postgres_import_and_cas_across_connections` against it; the test passed.
The same job passed formatting, `cargo check --locked --all-targets`, the full
`cargo test --locked --all-targets` suite (522 passed, 19 ignored across test
binaries), and `cargo clippy --locked --all-targets -- -D warnings`. The local build
coordinator deferred compilation because Windows C: had 0.6 GiB free (5 GiB
required), while WSL had 747.3 GiB free. No local PostgreSQL result is
claimed. This PR remains a foundation and #1436 remains open.
