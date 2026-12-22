# Quantum saver Unit 7 correction 1

Status: accepted correction design for rejected candidate `c26ce3a8`.

## Required invariants

1. One durable attempt exposes at most one runnable saver.
2. A receipt is executable only when the official saver decodes the exact bytes sealed by its manifest.
3. Every v8 receipt remains readable history. A missing manifest makes it non-executable instead of invalidating migration.
4. Output state permits only `absent -> PendingPut` or `ProvisionalWrites -> PendingPut`.
5. A failed or ambiguous Resume dispatch retains a typed capability that can restore or classify the attempt.

## Activation alternatives

Shape A adds one private, non-clone activation permit to `DispatchedAttempt`. Activation borrows the
dispatch mutably, validates stored state, and consumes the permit immediately before infallible proxy
construction. A second activation fails because the permit is absent. Resume dispatch errors retain
either the original verified claim or the dispatched capability so exact stored state can be resolved.

Shape B adds an immutable `quantum_saver_activations` table keyed by run and attempt. It supplies a
cross-process marker but adds schema, triggers, crash states, and migration work for state already
owned by the non-clone `DispatchedAttempt`.

Choose Shape A. The dispatch capability is already unique and cannot be reconstructed after restart.
Existing Unit 6 recovery classifies a dispatched attempt whose process dies as `outcome_unknown`.
Shape B is required only if a later design reconstructs dispatch capabilities or permits concurrent
service processes.

## Official readback protocol

Attestation and Resume verification use the same ordering:

1. Close the proxy and join registered operations when attesting.
2. Read the selected frontier and complete ancestor snapshot from SQLite.
3. Outside a SQLx transaction, call the exact official saver for every entry.
4. Require the exact thread, namespace, row ID, decoded checkpoint ID, parent, body, metadata and pending writes.
5. Start `BEGIN IMMEDIATE`, reload the raw snapshot and require identical fingerprints.
6. Insert the receipt, manifest and entries atomically for attestation, or return a verified Resume capability.

No ID-less, list, latest, or fallback read is permitted.

## Migration and output state

`verify_v9` validates every manifest that exists but does not require every historical receipt with a
matching saver-kind string to have a manifest. `verify_resume_checkpoint` remains the execution gate
and requires the exact manifest and official-decoder readback. No schema-version bump is needed because
v9 is unmerged and this correction adds no table.

`register_put` accepts only a missing output or `ProvisionalWrites`. It rejects `PendingPut`,
`Committed`, and `Poisoned`, restores the in-flight count on rejection, and leaves `latest_outputs`
unchanged.

## Failing-first checks

- one dispatch cannot activate two prepared savers;
- malformed type, body, embedded ID, or process-reopened bytes cannot become executable receipts;
- a populated v8 receipt using `quantum_sqlite_v1` remains readable but cannot resume without a manifest;
- sequential and concurrent same-ID puts reject the second writer while preserving the first body;
- provisional writes can still transition to one committed put;
- Resume dispatch failure returns the claim before commit or a dispatch capability after commit.

The independent correctness reviewer proposed both shapes and selected Shape A. Root accepted it before
production edits. Implementation qualification and the independent code re-review were open at
this correction stage and later closed at `b41b1495`.

## RED evidence

Exact pre-fix head `19460193` plus the regression tests produced these intended failures:

- `one_dispatch_cannot_activate_two_prepared_savers`: second activation returned `Ok`.
- `committed_or_pending_checkpoint_body_cannot_be_rewritten`: the committed body replacement returned `Ok`.
- `attestation_rejects_bytes_the_official_saver_cannot_decode`: malformed MessagePack was attested.
- `attestation_rejects_wrong_saver_type_and_embedded_checkpoint_id`: the wrong saver type was attested.
- `v8_reserved_saver_kind_remains_readable_history_only`: reopen returned
  `InvalidStoredState("invalid quantum saver manifest ownership")`.
- `resume_dispatch_precommit_failure_returns_claim_authority`: the error type was bare
  `QuantumRunError`, while the stored attempt remained `claimed` and its claim authority was lost.
- `resume_dispatch_postcommit_failure_returns_dispatch_authority`: the error type was bare
  `QuantumRunError`, while the stored attempt remained `running` and its dispatch authority was lost.

Each command ran through `scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime` and
failed at its behavioral assertion after successful compilation.
