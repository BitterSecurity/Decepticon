# Quantum saver Unit 7 grounding

## Objective

Qualify and integrate the durable local Quantum checkpoint saver used by one exact Decepticon
Quantum run. A saver checkpoint may become resumable only through the immutable receipt and graph
pin already owned by the WorkStore. This unit must work on Linux and native Windows and must not
add invocation, a Python fallback, PostgreSQL as the local default, or a second authorization model.

## Current authoritative boundary

- Base: `main@93f48aac604d658105ca8323c5b0601a24ef29eb`.
- Unit 6 schema v8 owns the logical run, attempts, bounded typed events, graph ID and revision
  SHA-256, stable checkpoint thread ID, and immutable checkpoint receipts.
- `quantum_run_checkpoints` is an index/proof table. It stores the exact namespace, checkpoint ID,
  parent, attempt, saver kind, canonical checkpoint map and digests, observed event sequence, and
  attachment time. It intentionally does not store Quantum checkpoint bodies or pending writes.
- `attach_quantum_checkpoint` verifies the dispatched attempt, exact thread ID, namespace and ID,
  canonical map hash, event ownership, parent receipt, and immutable replay before committing a
  receipt. Pausing later selects an attached receipt; resume is authorized only from that exact
  selected receipt and the run's pinned graph.
- The WorkStore is `state/engagements/index.sqlite`, SQLx SQLite, one pooled connection, WAL,
  `synchronous=FULL`, five-second busy timeout, schema migration under a private init lock, Unix
  `0700/0600`, and Windows owner/DACL/reparse/hard-link validation with retained directory and file
  handles.
- The product holds a single service-process lease. A saver is host-owned and must never be
  accessible from the engagement sandbox.

## Quantum saver facts

- The locked Quantum core is `quantum-agent-checkpoint 0.0.1` through
  `quantum-agent-harness 0.0.3`. Its public `BaseCheckpointSaver` contract supports exact get/list,
  put checkpoint, put pending writes, delete, copy, prune, and typed serialized values.
- `quantum-agent-checkpoint-sqlite 0.0.1` is the only published Quantum SQLite saver version found
  on 2026-12-22. It owns a dedicated SQLite thread and `checkpoints`/`writes` tables. Each awaited
  write returns after its SQLite operation. A caller-opened connection can set durability pragmas.
- That crate pins `rusqlite 0.37` with bundled SQLite and therefore `libsqlite3-sys 0.35.0`.
  Decepticon's current lock selects `libsqlite3-sys 0.40.0` for SQLx 0.9.1. A disposable Cargo
  resolution proved that both stacks can unify on 0.35.0, so this is not an intrinsic links
  conflict. It would, however, downgrade the locked SQLx SQLite FFI and add a second driver plus a
  bundled native library; the exact product lock, builds, and both platforms must qualify it.
- Old draft PR #1421 opened the published saver over `index.sqlite` with another connection and
  retained a cloned WorkStore as a guard. It predates the v8 run/receipt model, edited the changelog
  directly, was never fully compiled or Windows-qualified, and is design input only.

## Required invariants

1. WorkStore remains the sole authority for logical run state, exact binding, graph pin, attempt
   capability, event sequence, and resumability. Saver rows alone never authorize execution.
2. No receipt may describe a checkpoint body that was not durably flushed and read back at the
   exact thread/namespace/ID. A crash may leave an unreferenced saver row, but must not leave an
   attached receipt whose body is absent, stale, mismatched, or on another graph/run.
3. The saver path and every SQLite sidecar are private, non-symlink/non-reparse, same-owner state.
   Windows path identity must remain held against replacement for the saver lifetime.
4. One stable saver namespace is derived from the exact run identity, not user input. Attempts may
   append checkpoints for that run but cannot cross-read or cross-write another run.
5. Reopen and process restart must recover the exact receipt-selected checkpoint. Unsupported graph
   revision, corrupted body/metadata, altered parent, wrong thread, missing body, or receipt mismatch
   fails closed without choosing a latest checkpoint implicitly.
6. The API should prepare the saver and attest/read back a checkpoint for Unit 8. It must not invoke
   the graph or duplicate Unit 6 lifecycle transitions.
7. Migration is additive and preserves existing v8 WorkStore data. No Python saver or in-memory
   fallback is allowed on production paths.

## Architecture choices to compare

- Published `SqliteSaver` on the WorkStore database.
- Published `SqliteSaver` on a separate protected per-run or shared saver database.
- A Decepticon `BaseCheckpointSaver` implemented on the existing SQLx/SQLite ownership boundary.
- A separate saver process is admissible only if it is demonstrably smaller and safer than the
  in-process choices; IPC must not create a second runtime authority.

## Qualification surface

- Exact put/read/list and pending-write parity needed by the graph.
- Awaited durable write, immediate readback, receipt projection, and exact receipt reopen.
- Crash windows: before saver write, after saver write/before receipt, and after receipt.
- Concurrent separate-process open and same-run isolation.
- Missing/corrupt body, metadata/config digest mismatch, parent mismatch, wrong graph pin, wrong run,
  wrong namespace, path replacement, and bounded-size rejection.
- Native Windows path/DACL/reparse/hard-link and real executable reopen; Linux mode/symlink and real
  two-process reopen.
- v8 data preservation through any additive migration, focused Clippy/rustfmt/tests, then the full
  package gate only after the exact candidate survives independent review.

## Scoring rubric

Score each 0-5:

1. Exact ownership/identity with no second authority or fallback.
2. Crash consistency and provable saver-to-receipt ordering.
3. Linux/Windows path, locking, and dependency compatibility.
4. Minimal boundary that enables Unit 8 without embedding invocation.
5. Executable qualification, corruption, restart, and independent-process tests.
6. Small coherent diff, additive upgrade safety, and supportable operations.

The selected design must satisfy every row before production adoption.
