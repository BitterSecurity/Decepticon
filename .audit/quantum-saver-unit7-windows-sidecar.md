# Windows official-saver sidecar boundary

Base: `ba475aece201e1266b0a0b35a02e961c5f740a4c`.

The protected WorkStore directory is the owner of `index.sqlite`, its WAL, SHM and rollback
journal. On Windows, the main file is created with a protected private DACL before SQLx opens it.
SQLite creates WAL and SHM later. They inherit the same two-principal private ACL from the held
engagement directory, so they are private but do not carry `SE_DACL_PROTECTED`.

The official saver must not read an existing sidecar until Decepticon has established the same
owner, single-link, non-reparse and exact private-ACL guarantees as the main file. Two shapes were
considered.

1. Harden existing sidecars through the existing `protect_path` boundary and retain its handles.
   This rejects a wrong owner, hard link, reparse point or replaced parent, then installs and
   verifies the exact protected private DACL before any official-saver connection opens.
2. Accept inherited ACLs after parsing their ACEs semantically. This requires a second ACL policy
   implementation and preserves an avoidable distinction between main and sidecar files.

Shape 1 is selected. It narrows a legitimate inherited file into the already-supported protected
state. It does not weaken the existing hard-linked-sidecar rejection and adds no new public API,
schema, transaction or ownership state. The init lock continues to serialize this boundary, and
the returned file handles remain owned by the prepared/active saver lifetime.

The RED regression failed 0/1 on native Windows at `0af949a4` with
`Store(UnsafePath(...index.sqlite-wal))`. After `e8ef6d64`, it passed 1/1. The complete native
Quantum run surface passed 38/38, the Windows private WorkStore integration passed 5/5, and the
exact hard-linked-sidecar rejection passed 1/1. Linux retained 37/37 Quantum run tests and passed
all-target Clippy with warnings denied, rustfmt and diff checks. Native Windows all-target Clippy
also passed with warnings denied in 10 minutes 1 second. Independent security correctness and
no-comments reviews passed exact code head `b41b1495`.
