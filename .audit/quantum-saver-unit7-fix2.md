# Quantum saver Unit 7 commit-recovery correction

Status: caller-owned pending-handle architecture accepted for candidate based on `93a4346d`.

## Failed premise

The rejected correction assumed that failure to observe a successful `Transaction::commit` means
the transaction did not commit. SQLite can commit the transaction while SQLx loses the
acknowledgement.
The same premise affects Resume dispatch and the final receipt-plus-manifest attestation commit.
Returning the pre-commit claim or a bare error after either boundary can therefore discard the only
authority that matches durable state.

The installed SQLx SQLite 0.9.1 worker confirms the cancellation mechanism in
`sqlx-sqlite-0.9.1/src/connection/worker.rs`: a successful COMMIT whose acknowledgement receiver is
gone sets `ignore_next_start_rollback`. A resolver returned only as an error value is insufficient,
because cancelling the future drops that value before the caller can receive it.

## Required outcomes

- A dispatch transition owns exactly one of a claim, an indeterminate resolution, or a dispatched
  capability. It never leaves the old claim live beside a returned dispatch capability.
- Resolution under `BEGIN IMMEDIATE` checks the exact run, attempt, token hash, revision, run state,
  attempt state, and dispatch event. It returns a claim when storage is still claimed, a fresh unique
  dispatch capability when storage committed dispatch, or the closed run when recovery already
  classified the attempt.
- A resolver read failure returns the same non-clone resolution capability for retry. It does not
  guess which side of the commit boundary won.
- An ambiguous attestation commit retains the immutable selection and manifest transcript. A
  resolver distinguishes no committed rows from an exact atomic receipt and manifest, reopens the
  official saver, repeats exact decoder readback, locks and compares the raw snapshot, and returns
  attested authority only after exact replay verification.
- Missing, partial, foreign, or mismatched durable rows fail closed. Resolution never inserts or
  repairs rows and never invokes the graph.

## Shape A: consumptive transitions with typed resolvers

`AttemptClaim` is synchronously converted into a non-clone `PendingQuantumDispatch` before the async
commit starts. The caller owns that handle while the commit future only borrows it mutably. The handle
enters an indeterminate state before the first await and is exhausted synchronously only after the
commit future observes success. Cancellation therefore returns control to a caller that still owns
the resolver. Its resolver consumes the pending handle and returns one of `Claimed(AttemptClaim)`,
`Dispatched(DispatchedAttempt)`, or `Closed(QuantumRun)`. A failed resolver keeps the same pending
handle available for retry.

The verified Resume wrapper combines `IndeterminateDispatch` with the prepared verified saver. Its
resolver first resolves durable dispatch, then either restores the verified claim, activates the
verified saver with the unique dispatch permit, or returns the closed run.

Attestation follows the same owner pattern. The caller synchronously moves `ActiveQuantumSaver`, the
dispatch capability, and the selection into a non-clone `PendingQuantumAttestation`. It also closes
admission to new saver operations before returning. Async quiescence, verification, and commit borrow
that handle. The handle retains the active or immutable connection-free snapshot across cancellation
and is exhausted only after exact success. Its resolver accepts any reopened `WorkStore`, reopens the
official saver from the protected database, repeats decoder and locked raw-snapshot verification, and
either commits the frozen plan when no rows exist or returns the exact already committed
`AttestedQuantumCheckpoint`. It preserves the pending handle after resolver failure. Successful
extraction returns both the dispatch capability and attested checkpoint.

This shape changes transition signatures but adds no schema and makes the compiler enforce one
owner for each authority.

## Shape B: durable operation-outcome rows

Add dispatch and attestation operation IDs with durable outcome rows. Callers query the operation ID
after a failed commit. This still needs a typed in-memory authority to reconstruct a claim or dispatch
permit, adds a schema version and migration, and duplicates state already encoded by the run,
attempt, receipt, and manifest rows. It also creates another atomicity contract without removing the
ambiguous COMMIT boundary.

Choose Shape A. Independent architecture review confirmed that cancellation makes a returned error
object insufficient and that the existing exact rows can resolve every supported state without a
schema change. An OS process crash still does not reconstruct secret capabilities. Existing startup
recovery classifies the abandoned claimed or dispatched attempt.

## Failing-first evidence required

1. Persist dispatch but surface an error. The old verified claim must not be returned as definitely
   pre-dispatch. Resolution must produce one dispatch capability and one active saver.
2. Cancel the dispatch future after SQLite processes COMMIT but before acknowledgement. The caller
   must retain the pending handle and resolve one exact dispatch capability.
3. Fail the first resolution read, then retry the retained resolver and obtain the same exact result.
4. Persist attestation but surface an error. Resolution through a reopened `WorkStore` must return
   the exact attested receipt after official decode and raw snapshot verification.
5. Cancel attestation after SQLite processes the final COMMIT. The caller-owned pending handle must
   still resolve the exact attested receipt.
6. Surface an attestation failure before the final commit. Resolution must report absent and must not
   create receipt or manifest rows.
7. Tamper with committed receipt, manifest, entry, or raw saver bytes. Resolution must fail closed
   without returning attested authority.

## Dispatch-only implementation unit

This writer owns the dispatch half only. The accepted concrete data shape is:

```text
AttemptClaim
  -> PendingQuantumDispatch { exact claim, Prepared | Indeterminate }
  -> Claimed(AttemptClaim) | Dispatched(DispatchedAttempt) | Closed(QuantumRun)

VerifiedResumeAttemptClaim
  -> PendingVerifiedResumeDispatch { pending dispatch, verified saver }
  -> Claimed(original verified claim)
     | Dispatched(DispatchedAttempt, ActiveQuantumSaver)
     | Closed(QuantumRun)
```

Both pending handles are non-clone caller-owned values. Commit and resolution borrow them mutably.
The claim becomes indeterminate before the first await. A failed commit or resolver preserves the
same handle. A successful acknowledged commit or exact resolver extraction exhausts it
synchronously. Attestation recovery remains a separate implementation unit.

## Dispatch RED evidence

At `503755f7` plus the failing behavioral test, this command:

```text
bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime \
  cancelled_dispatch_commit_retains_exact_resolution_authority -- --nocapture
```

used a real SQLx SQLite commit hook to pause COMMIT, left the borrowed future pending, released
SQLite, observed `running` through a separately reopened `WorkStore`, and dropped the future before
its acknowledgement was polled. The assertion then failed exactly as predicted:

```text
a cancelled acknowledgement lost the only dispatch resolver: Err(StaleCapability)
test result: FAILED. 0 passed; 1 failed; 555 filtered out
```

## Dispatch GREEN evidence

The dispatch implementation synchronously moves each claim into a non-clone pending handle. The
borrowed commit future marks it indeterminate before its first await and exhausts it only after an
acknowledged commit. Resolution uses `BEGIN IMMEDIATE`, the exact run and attempt IDs, claim-token
hash, claim revision, run and attempt states, dispatched timestamp, and the unique dispatch event.
Read, missing-run, and state conflicts preserve the pending handle for retry.

The original cancellation command passed at the implementation head:

```text
test work_store::quantum_run::tests::cancelled_dispatch_commit_retains_exact_resolution_authority ... ok
test result: ok. 1 passed; 0 failed; 556 filtered out
```

The focused `dispatch` surface passed 19 tests. It includes the actual lost-ack cancellation, a
separately reopened `WorkStore`, exact claimed and dispatched resolution, resolver read failure and
foreign-store conflict retention, one verified Resume extraction into exactly one dispatch plus
active saver, one activation permit, startup classification, and dispatch admission checks.

```text
test result: ok. 19 passed; 0 failed; 538 filtered out
```

The complete adjacent Quantum run surface also passed:

```text
test result: ok. 36 passed; 0 failed; 521 filtered out
```

This is the dispatch half only. Ambiguous attestation commit recovery and its tamper/replay
qualification remain for the next Unit 7 implementation unit.

## Attestation implementation checklist

- [x] Reproduce lost attestation acknowledgement with a real SQLx SQLite COMMIT barrier.
- [x] Commit the failing behavioral test before the implementation.
- [x] Begin synchronously closes saver admission and owns dispatch, selection, and event sequence.
- [x] Borrowed preparation leaves cancellation in `Closing` and freezes a connection-free plan.
- [x] Borrowed commit leaves ambiguous cancellation in retryable `Prepared`.
- [x] Reopened-store resolution repeats official saver decode and locked raw-snapshot validation.
- [x] Exact replay confirms, absence inserts once, and partial or conflicting rows fail closed.
- [x] Resolver failure retains the same pending authority for retry.
- [x] Synchronous finish extracts one dispatch plus one attested checkpoint exactly once.
- [x] Focused tests, adjacent tests, all-target Clippy, formatting, and diff checks pass.

The selected state shape is `Closing -> Prepared -> Confirmed -> Exhausted`. `Closing` owns the
active saver after admission has closed. `Prepared` owns an immutable connection-free receipt and
manifest plan plus the dispatch capability. `Confirmed` is the only state that synchronous finish
can consume. A pre-commit abort can consume only `Closing` or a `Prepared` state whose final COMMIT
has never begun. This keeps each authority under one non-clone owner and makes cancellation a state
the caller can resolve instead of an error value a cancelled future can discard.

## Attestation RED evidence

The focused test installs a commit hook on the exact SQLx connection used by the final attestation
transaction. It releases SQLite, observes one complete receipt, manifest, and manifest entry through
a separately reopened `WorkStore`, then drops the borrowed acknowledgement future. At the failing
head, the caller-owned handle cannot resolve because the old future moved the active saver and
selection out before awaiting COMMIT:

```text
bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime \
  cancelled_attestation_commit_retains_exact_resolution_authority -- --nocapture

a cancelled acknowledgement lost the attestation resolver: StaleCapability
test result: FAILED. 0 passed; 1 failed; 557 filtered out
```

## Attestation GREEN evidence

The caller-owned handle now moves through `Closing`, `Prepared`, `Confirmed`, and `Exhausted`.
Preparation freezes the exact timestamp, receipt, manifest entries, totals, digests, selection, run,
graph, thread, operation, predecessor, and event sequence without retaining a SQL connection.
Resolution through a separately reopened exact `WorkStore` opens the official saver under the init
lock, repeats decoder readback, and revalidates dispatch plus the raw snapshot under
`BEGIN IMMEDIATE`. Exact rows confirm, no rows insert the frozen plan once, and partial or conflicting
rows fail closed. Foreign-store, closed-pool, receipt, manifest, entry, raw-byte, and partial-entry
failures all preserve the pending handle for retry. Abort fails after the ambiguous COMMIT begins,
and synchronous finish extracts the dispatch plus attested checkpoint once.

```text
bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime attestation -- --nocapture
test result: ok. 5 passed; 0 failed; 553 filtered out

bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime \
  work_store::quantum_run::tests -- --nocapture
test result: ok. 37 passed; 0 failed; 521 filtered out

bash scripts/dev-rust.sh clippy -p decepticon-quantum-runtime --all-targets -- -D warnings
Finished `dev` profile [unoptimized + debuginfo]
```
