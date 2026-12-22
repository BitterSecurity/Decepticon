# Quantum saver Unit 7 synthesis

Status: **final code `b41b1495` PASS on Linux and native Windows; final independent correctness
and no-comments reviews PASS; publication remains pending**.

Base: `93f48aac604d658105ca8323c5b0601a24ef29eb`.

Independent design review: PASS, followed by an exact-source re-read PASS for reviewed synthesis SHA-256
`b7b3d765fc9cafb09d47126ecf146dd5e5982ad393fede0088cbc1a5e198d536`. The review accepted the
corrected ownership, ancestor closure, lifecycle, proxy state machine, cancellation barrier,
digest, migration, lock-order and Unit 7/8 boundaries. At that design stage it explicitly did not
count implementation qualification as passed. The later production implementation and corrections
closed independent code review and native qualification at `b41b1495`.

The rejected implementation candidate `c26ce3a8` was corrected with failing-first behavioral
commits `de8efc49` and `b90f2774`, followed by production correction `ae2adbdb`. Later corrections
added caller-owned recovery for ambiguous dispatch and attestation commits. Final review then found
that tests still used the deleted pre-attestation checkpoint attachment path and that the synthetic
v6 upgrade fixture retained v9 saver objects. Code commit `83088ad7` migrates those tests to the
official attestation and verified Resume path, deletes the legacy test API, and reconstructs an
actual v6 fixture. Follow-up commit `965c459c` uses the direct `matches!` form required by the
all-target Clippy gate. The focused `work_store::quantum_run::tests::` surface passed 37/37. The
exact v6 upgrade test passed 1/1. All-target Clippy passed with warnings denied. These focused
results did not replace the then-pending native Windows or final review gates. The full runtime package
command passed with exit 0. Its library target passed 542 tests with 16 declared
environment-dependent tests ignored. Every binary, integration, and documentation target
completed with zero failures. Native Windows later exposed and closed the inherited-sidecar ACL
boundary in `0af949a4`/`e8ef6d64`. At `b41b1495`, native Quantum tests passed 38/38, private
WorkStore tests passed 5/5, exact hard-link rejection passed 1/1, and all-target Clippy passed with
warnings denied. Independent security correctness and no-comments reviews passed that exact head.

## Decision

Use the locked official `quantum-agent-checkpoint-sqlite 0.0.1` saver in the protected WorkStore
`state/engagements/index.sqlite`. Decepticon owns a run-scoped proxy, a composite saver manifest,
and the only transition from stored bytes to an executable checkpoint receipt. Quantum continues
to own checkpoint serialization, parent traversal, metadata filtering, and pending-write behavior.

The official saver commits bytes first. A later SQLx `BEGIN IMMEDIATE` transaction reads the exact
raw rows, inserts the complete immutable manifest and entries, and inserts the Unit 6 receipt in the
same WorkStore transaction. A crash can therefore leave no checkpoint, an unauthoritative orphan,
or one manifest plus receipt. It cannot leave half a manifest with an authoritative receipt.

This unit adds no graph builder, invocation, model call, client route, Python fallback,
PostgreSQL local default, or automatic restart invocation.

## Measured pre-code facts

- The real product lock can add direct `quantum-agent-checkpoint = 0.0.1` and
  `quantum-agent-checkpoint-sqlite = 0.0.1`. It resolves one `libsqlite3-sys 0.35.0` used by SQLx
  0.9.1 and rusqlite 0.37.0, downgrading the current locked FFI from 0.40.0. Linux focused check
  passed, followed by 28 focused WorkStore tests with zero failures.
- A real official-saver interrupt/resume probe changed the selected checkpoint's pending writes
  from one `__interrupt__` row to five rows including two `__resume__` writes. A manifest must
  freeze those writes before dispatch but permit the exact active resume attempt to consume them.
- A real official-saver subgraph interrupt created root and subgraph rows. The subgraph metadata
  `parents` map named the root checkpoint. A single-row seal is insufficient.
- The official saver uses `INSERT OR REPLACE` for checkpoint bodies and special pending writes.
  With SQLite's default `recursive_triggers=0`, a body freeze requires `BEFORE INSERT` as well as
  update and delete protection.
- Quantum's delta-history loader follows each selected checkpoint's `parent_checkpoint_id` chain
  and reads ancestor bodies and writes when a Delta/BinOp channel has no current value. The
  composite `checkpoint_map` is therefore only the selected frontier, not the complete read set.
- Windows Rust 1.100.1 compiled the exact production connection shape with direct bundled
  `rusqlite 0.37.0`: caller-owned `Connection::open`, five-second busy timeout, foreign keys,
  WAL, `synchronous=FULL`, then `SqliteSaver::from_conn`. The official saver shared the protected
  WorkStore database and WAL, closed, reopened through the same shape, and recovered the exact
  checkpoint. The native test passed 1/1 in 0.11 seconds after a 17 minute 7 second build. The
  retained executable is 10,314,752 bytes with SHA-256
  `fa960f0f87d411d3bd5e9e8aab2569a8a95fb0d5b847a4e08e21ef9442dc51de`.

## Domain types and ordering

```text
PreparedQuantumSaver
  exact run revision, stable thread, graph pin, protected backend
  may inspect but exposes no Saver

VerifiedResumeCheckpoint
  exact selected receipt, selected frontier and ancestor dependency closure verified while paused
  is not an invocation capability

ActiveQuantumSaver
  exact scoped Saver, constructible only from the matching DispatchedAttempt
  non-clone owner; lends only its guarded Saver to the one Unit 8 invocation

AttestedQuantumCheckpoint
  manifest and receipt committed together for a quiescent checkpoint set
```

The required sequence is:

```text
prepare protected backend (not runnable)
  -> for Resume: verify exact selected manifest while still paused and writes remain frozen
  -> claim attempt, consuming the matching run revision and VerifiedResumeCheckpoint for Resume
  -> commit dispatch in WorkStore
  -> activate scoped saver
  -> Unit 8 may poll Quantum exactly once
  -> await graph saver flush and ordered event observation
  -> attest complete composite checkpoint map
  -> commit pause or terminal lifecycle
```

No API returns a production `Saver` before dispatch. A saver-open or resume-verification failure
occurs before claim and leaves Ready, Retryable or Paused unchanged. The claim transaction
revalidates that the exact receipt is still selected and the run revision still matches. If an
already-claimed Resume must fail before dispatch for another reason, its transition restores
Paused with the same selected receipt; Start and Retry keep the existing Retryable transition.
Every failure after dispatch follows Unit 6's ambiguous/terminal classification.

## v9 schema

Migration v9 precreates and exactly verifies the official compatible tables before any rusqlite
connection opens:

- `checkpoints(thread_id, checkpoint_ns, checkpoint_id, parent_checkpoint_id, type, checkpoint,
  metadata)` with primary key `(thread_id, checkpoint_ns, checkpoint_id)`;
- `writes(thread_id, checkpoint_ns, checkpoint_id, task_id, task_path, idx, channel, type, value)`
  with the official primary key `(thread_id, checkpoint_ns, checkpoint_id, task_id, idx)`;
  `task_path` participates in official read order but not row identity.

It adds:

### `quantum_saver_manifests`

One header per attested Unit 6 receipt address. It stores run, attempt, observed event, exact thread,
the receipt namespace key, addressed raw namespace/ID, the logical predecessor receipt address,
attempt ordinal, graph ID/revision, canonical receipt config digest, addressed raw metadata
digest, entry count, length-delimited manifest digest, raw byte totals, saver format version, and
timestamp. It
is append-only. An exact foreign key binds the receipt key/ID to the Unit 6 receipt; the private
insertion and every reopen recompute and verify the key from the stored raw namespace.

### `quantum_saver_manifest_entries`

One entry for every distinct namespace/ID named by the canonical `checkpoint_map`, including the
addressed checkpoint, plus every same-namespace ancestor reached by following raw
`parent_checkpoint_id` links to the root. Each entry stores its role (`selected` or `dependency`),
parent ID, raw checkpoint and metadata digests, ordered pending-write digest, raw byte counts, and
deterministic ordinal. It is append-only and belongs to one header. Cycles, a missing ancestor,
cross-thread ancestry, or an ancestry chain that exceeds the bounded manifest budget fails closed.

Quantum's root checkpoint namespace is the empty string, while the v8 receipt schema deliberately
requires a non-empty bounded namespace. Do not weaken or rebuild the already-shipped v8 ownership
tables in this unit. The manifest stores the exact raw Quantum namespace, including empty root.
The Unit 6 receipt uses the versioned, domain-separated product key
`qns_<lowercase_hex(SHA-256("decepticon-quantum-ns-v1\\0" || u64_be(raw_namespace_byte_len) || raw_namespace_utf8_bytes))>`.
The resulting 68-byte ASCII key is non-empty, bounded by the existing 512-byte receipt limit, and
does not alias an unframed namespace concatenation. This is an address projection only, never a
replacement for the raw namespace.
The server-owned receipt map records that product key in `configurable.checkpoint_ns` and records
the exact raw namespace plus full composite Quantum map under the reserved `decepticon` object.
Only the manifest loader converts back to a Quantum config; Unit 8 never passes the receipt JSON
directly to the engine. Tests must cover empty root, nested namespaces, and an attempted key/raw
mismatch. Checkpoint IDs remain the exact non-empty Quantum IDs.

The Unit 6 receipt parent is product lineage, not the official saver's raw parent ID. A Resume
receipt names the exact receipt it resumed as its predecessor. A Start or Retry receipt has no
predecessor. Every official raw parent remains in its manifest entry, including intermediate
checkpoints that have no Unit 6 receipt. This preserves the existing receipt foreign key without
inventing receipts for internal saver rows.

The manifest header, every entry, and `quantum_sqlite_v1` receipt commit in one SQLx transaction.
Existing v8 receipts remain readable history. No migration invents a manifest, so they are not
executable through the new loader.

## Scoped official saver

The raw official saver is private. The proxy implements `BaseCheckpointSaver` and:

- fixes the server-generated stable thread ID and current attempt metadata;
- accepts only bounded namespaces, checkpoint IDs, task IDs, task paths, channels, values, and
  metadata;
- rewrites reserved metadata keys to the exact run, attempt, graph ID and graph revision;
- delegates get/list/put/write to the official saver without reserializing typed values;
- resolves an ID-less get first to the latest attempt-local output registered for that namespace,
  waiting when its highest put is still pending; otherwise Resume resolves to the exact verified
  selected address and Start or Retry returns `None`, so no database-wide orphan becomes implicit
  latest authority;
- permits exact reads only for the verified selected frontier, its sealed ancestor dependency
  closure, or checkpoint IDs produced by this active attempt;
- synchronously registers every delegated `put` as `PendingPut` before returning its future, or
  claims an existing `ProvisionalWrites` address, then changes it to `Committed` or `Poisoned`
  when the official saver resolves;
- permits `put_writes` for a selected Resume member or an attempt-local output; an unknown bounded
  active-attempt address is synchronously registered as `ProvisionalWrites` before its future is
  returned because Quantum may poll task writes before the save task reaches `put`;
- allows a later matching `put` to promote `ProvisionalWrites`, makes reads wait only for
  `PendingPut`, rejects reads from provisional or poisoned output, and rejects flush/attestation
  while any provisional, pending, or poisoned output remains;
- filters list results to those authorized IDs and rejects cross-thread configs;
- rejects generic delete, copy, prune, paths, and unscoped global access; and
- maps backend failures to typed Decepticon errors without memory, Python, or PostgreSQL fallback.

The wrapper is attempt-scoped because run metadata differs across retry/resume. The raw database
path, saver, and receipt builder never reach clients or OpenShell. A small synchronous mutex owns
an authorization phase `Open -> Closing -> Closed`, an in-flight operation count, and the bounded
attempt-local authorization state machine
`ProvisionalWrites -> PendingPut -> Committed` or `Poisoned`; a per-output notifier wakes readers
and attestation.
Every proxy method synchronously registers itself while the phase is `Open` before returning its
future and unregisters on every completion path. No database call or await occurs while the mutex
is held. `ActiveQuantumSaver` is not cloneable and never returns the raw official saver. Unit 8 may
borrow a guarded `Saver` only for its one invocation; any engine clone shares the same phase and
authorization state.

Each returned future owns an RAII operation guard. The guard's `Drop` always decrements the
in-flight count, including cancellation before first poll or while awaiting the SQLite thread.
Successful completion updates address state and disarms its mutation-poison action before dropping
the guard. A dropped or failed `put`/`put_writes` marks its address when applicable and the
attempt-wide mutation state `Poisoned`; a dropped read only unregisters. Every path notifies close
waiters. Scheduler tests cancel futures before first poll, during backend wait, and after a sibling
write, proving Closing terminates and attestation fails instead of hanging or sealing ambiguity.

Attestation consumes `ActiveQuantumSaver`, atomically changes `Open` to `Closing`, and rejects all
new proxy call. It then waits for every already-registered call to unregister, requires every
address to be `Committed`, and rejects unmatched provisional, address poison, or attempt-wide
mutation poison. Only this
quiescent state may begin the SQLx transaction. Success changes the phase to `Closed`; failure
after dispatch also leaves it closed and follows the existing terminal/ambiguous lifecycle rather
than reopening execution. This close barrier prevents a retained engine clone from racing an
unregistered saver or write future into or after the manifest transaction.

## Attestation and digest

Attestation consumes the `ActiveQuantumSaver` together with its `DispatchedAttempt`, exact Quantum
checkpoint config, and observed event sequence. It awaits no saver call while a WorkStore
transaction is open.

Before the transaction, the close barrier has joined all registered saver futures and the ordered
event listener. Then a single SQLx `BEGIN IMMEDIATE`:

1. reloads run and attempt and validates the dispatch capability and immutable graph pin;
2. canonicalizes the full raw Quantum checkpoint map and requires the addressed namespace/ID plus
   every distinct selected member;
3. walks each selected member's same-namespace raw parent chain and reads the complete distinct
   selected-plus-dependency closure and its ordered writes from the official tables;
4. validates exact thread, acyclic ancestry, parent relationships, server-owned metadata, bounds
   and selected-map plus ancestor closure;
5. hashes the normative versioned transcript below;
6. derives and verifies every domain-separated receipt namespace key, then inserts or verifies the
   reserved `quantum_sqlite_v1` Unit 6 receipt through a private in-transaction helper;
7. inserts the manifest header and all entries or verifies byte-identical replay; the immediate
   header-to-receipt foreign key is therefore satisfied without a deferred constraint;
8. commits before returning `AttestedQuantumCheckpoint`.

Resume loads only the receipt-selected manifest. It recomputes every selected and dependency entry
and the header and compares the current supported graph pin. The active proxy may use verified
ancestors for Quantum's delta-history reads. It never asks the raw saver for `latest` and never
promotes an orphan.

The manifest digest is `SHA-256("decepticon-quantum-manifest-v1\\0" || framed_header ||
framed_entries)`. Every variable field is encoded as `u64_be(byte_len) || bytes`; optional fields
start with one `0x00`/`0x01` presence byte; unsigned integers are `u64_be`; roles use fixed one-byte
tags. Header fields are, in order: saver format, run ID, attempt ID and ordinal, thread ID, receipt
namespace key, addressed raw namespace and ID, optional predecessor receipt key and ID, graph ID,
graph revision SHA-256, receipt config SHA-256, addressed metadata SHA-256, observed event sequence,
entry count, checkpoint bytes total, metadata bytes total, and writes bytes total. Entries are
ordered first by role (`selected`, then `dependency`), then raw namespace bytes and checkpoint ID
bytes. Each entry frames role, raw namespace, ID, optional raw parent ID, checkpoint type, raw
checkpoint bytes SHA-256 and byte length, raw metadata bytes SHA-256 and byte length, ordered writes
digest, writes count and writes byte total. The writes digest uses the domain
`"decepticon-quantum-writes-v1\\0"` followed by rows in the official saver's exact order using
SQLite BINARY semantics by `task_path, task_id, idx`; each row frames task path, task ID, signed
index as `i64_be`, channel,
type and raw value bytes. The Unit 6 receipt `metadata_sha256` must equal the addressed selected
entry's raw metadata digest. Its config digest must equal the canonical server-owned product map
containing the derived receipt key and exact raw composite map. Parsed metadata must also contain
the exact reserved run, attempt and graph fields before any raw digest is trusted. Golden transcript
tests pin empty/optional framing, entry order, official write order, and all digest relations.

The raw test-only `attach_quantum_checkpoint` API is deleted. Composite attestation is the only
path that creates the reserved saver kind. Historical non-production saver kinds remain readable
but cannot construct `VerifiedResumeCheckpoint`.

## Mutation policy

Checkpoint bodies in a manifest are immutable. Triggers reject `BEFORE INSERT`, `BEFORE UPDATE`,
and `BEFORE DELETE` for a sealed thread/namespace/ID. `BEFORE INSERT` covers the official saver's
`INSERT OR REPLACE` behavior.

Pending writes are frozen while the run is paused and while an exact resume attempt is merely
claimed. They may change only when all of the following are true:

- the member has role `selected` in the selected manifest of the active run, never merely
  `dependency`;
- no committed dependency entry for that run seals the same raw address at an attempt ordinal
  greater than or equal to the active Resume attempt ordinal;
- the active attempt operation is `resume` and names that exact selected receipt;
- the attempt is `dispatched`; and
- the run is `running` with that exact active attempt.

This narrow SQL predicate permits Quantum's post-dispatch `__resume__` and command writes. It does
not permit pre-dispatch mutation, another attempt, another run, retry after an ambiguous crash, or
mutation of an unrelated manifest. Once the attempt becomes inactive or terminal, the rows freeze
again. The next quiescent checkpoint set receives a new manifest; its dependency entries close the
old selected row's write window in the same manifest transaction, before the later lifecycle
transaction marks the attempt paused or terminal.

The trigger compares joined integer attempt ordinals, never timestamps or lexical checkpoint IDs.
Earlier dependency history does not grant or revoke a current capability; the current attempt's
dependency seal is the exact close boundary.

Before claiming Resume, `verify_resume_checkpoint` compares every selected and dependency body,
metadata, parent and pending-write digest while the rows remain frozen. Claim consumes that typed
verification and atomically rechecks the selected receipt and run revision. After dispatch, a crash
is never automatically retried, so consuming the selected manifest cannot cause a second
invocation.

## Storage and lock boundary

The WorkStore migration and saver setup use the existing private init lock. A caller-owned
rusqlite connection opens the canonical existing `index.sqlite` read-write, enables foreign keys,
WAL, five-second busy timeout and `synchronous=FULL`, then moves into `SqliteSaver::from_conn`.
The runtime therefore declares and uses exact direct `rusqlite 0.37` with bundled SQLite in
addition to the official checkpoint crates; it does not reach through a transitive dependency or
use `from_conn_string` on the production path.

The saver write commits before attestation. The manifest and receipt then commit atomically in the
same database and WAL. `BEGIN IMMEDIATE` is the global serialization point; correctness does not
depend on a per-wrapper mutex.

Unix revalidates the main file and present sidecars as private regular non-symlink files with
`0600`; the parent remains `0700`. Windows uses the retained WorkStore parent/main-file identities,
verifies present sidecars are same-owner private non-reparse single-link files, and keeps any new
guard set on the saver resources rather than mutating WorkStore's immutable guard vector. Empty
sidecars are never manufactured. Whether sidecar handles remain open is decided only by the native
close/reopen measurement.

## Crash states

| Boundary | Durable state | Authority |
|---|---|---|
| before saver commit | no complete body | none |
| after saver commit, before attestation | complete orphan rows | none |
| during manifest transaction | orphan, or full manifest plus receipt | none, or exact receipt |
| after manifest commit | immutable composite manifest plus receipt | exact receipt after graph check |
| after resume dispatch mutates writes | consumed parent plus active attempt | no retry after crash |

## RED/GREEN sequence

1. Lock and migration RED/GREEN: exact dependency graph, v8 preservation, official tables,
   manifests, entries, triggers and idempotent reopen.
2. Scope RED/GREEN: official saver parity, bounds, reserved metadata, cross-thread rejection and
   non-runnable preparation.
3. Composite attestation RED/GREEN: root/subgraph manifest closure, raw digests, exact replay,
   reserved receipt path and corruption rejection.
4. Resume mutation RED/GREEN: writes blocked before dispatch, permitted only for exact active
   dispatched resume, and frozen after terminal/ambiguous state.
5. Crash/process RED/GREEN: deterministic barriers at every durable boundary and exact reopen in a
   second process.
6. Linux and native Windows qualification, full runtime gate, Clippy, rustfmt, diff check,
   independent correctness and no-comments review, then ready PR.

If the official dependency or same-file dual-driver path fails real Linux or native Windows
qualification, stop and return to architecture. Do not silently substitute a custom saver,
separate file, memory, Python, or PostgreSQL.

## Required qualification

- actual product lock and one native SQLite link;
- official saver put/get/list/parent/pending-write parity and process reopen;
- v8-to-v9 row preservation and old receipt non-executability;
- composite root/subgraph manifest and each independent corruption class;
- same-ID `INSERT OR REPLACE` rejection after sealing;
- exact resume writes blocked pre-dispatch, allowed post-dispatch, then frozen;
- body-first orphan and manifest transaction crash windows;
- Linux modes/symlink/two-process behavior;
- native Windows ACL/reparse/hard-link/WAL-SHM close/reopen and real executable behavior;
- absence of production `Saver::memory`, Python checkpoint, PostgreSQL local default, raw saver,
  global list, and `latest` resume authority.

## Publication integration gates

Docker, ARM64 smoke, Windows packaged service and the existing SQLx matrix after the FFI downgrade
remain PR/release integration gates. They are not represented as locally passed by Unit 7 and must
complete successfully, or have their unavailable state recorded accurately, before protected merge.

## Principles applied

- **Redesign From First Principles**: stored bytes and executable authority are separate facts.
- **Attack the Premise**: real resume and subgraph probes replaced the unsafe immutable-write and
  single-row assumptions.
- **Model the Domain**: prepared, verified, active and attested states are distinct types.
- **Boundary Discipline**: Quantum serialization stays in the official saver; product authority
  stays in WorkStore.
- **Type System Discipline**: a claimed attempt cannot obtain an active saver.
- **Make Operations Idempotent**: exact orphan, manifest and receipt replay converge explicitly.
- **Separate Before Serializing Shared State**: exact run scope precedes the one SQL transaction
  that serializes manifest authority.
- **Sequence Work into Verifiable Units**: dependency, schema, scope, composite attestation,
  resume mutation and crash behavior have independent RED/GREEN brackets.
- **Prove It Works**: real official saver, graph, Linux and native Windows evidence gate adoption.
