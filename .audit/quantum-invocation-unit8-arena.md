# Quantum invocation Unit 8 arena synthesis

## Result

Candidate A is the base. The cross-judge scored A 26/30 and B 19/30 against linear authority,
saver correctness, observation safety, lifecycle completeness, shared product contract, and proof
quality. The main review reached the same choice after reading both candidates end to end and
checking their claims against `origin/main@8288852e` and Quantum Agent 0.0.1.

Cross-family diversity was unavailable because the configured arena runners and judge inherit the
parent model. The candidates were still blind and wrote to separate temporary directories. This is
a reduced-diversity architecture comparison, not a cross-family consensus claim.

## Why A won

A alone retained authority across dispatch activation, observation, cancellation, attestation, and
terminal COMMIT acknowledgement loss. It durably requests cancellation before signalling
`RunControl`, uses only current saver outputs for the final frontier, requires sealed output for
success, and specifies focused, full Linux, and native Windows qualification.

B's cancellation signal precedes its durable transition and later calls the existing consuming
cancel API. Its resume frontier can reselect predecessor bytes, its completed/failed paths can close
without sealing current saver output, and its tool projection requires a name absent from finish and
error events.

## Mandatory corrections to the base

1. Add `WorkRuntimeRegistry` to the composition boundary. Attach and compare the exact work,
   intent, binding digest, and runtime generation before claim and again immediately before dispatch.
2. Replace A's false assumption that v9 has no observations. Current main exposes and tests them.
   Migrate them deterministically into the v10 idempotency table.
3. Keep retained pre-dispatch rejection, cancel, and terminal pending capabilities. No SQLite future
   may consume the sole recovery authority.

## Three coherent grafts from B

1. Deterministic v9 observation backfill using existing immutable sequence, digest, and timestamp.
2. `QuiescentQuantumSaver` typestate so only flushed, non-poisoned current output can be sealed.
3. A fixed non-secret graph-stop marker and crash-cutpoint recovery, restricted so a marker alone
   never authorizes checkpointed completion. Exact manifest binding remains mandatory.

The synthesis does not graft B's second supervisor model, signal-first cancellation,
predecessor-seeded frontier, unsealed terminal paths, or required tool name.

## Main-agent scores

| Criterion | A | B |
|---|---:|---:|
| Linear authority | 5 | 3 |
| Saver correctness | 5 | 3 |
| Observation safety | 5 | 4 |
| Lifecycle completeness | 4 | 3 |
| Shared product contract | 3 | 3 |
| Proof quality | 4 | 3 |
| **Total** | **26** | **19** |

The shared-product score stays at three until the accepted design's live runtime correction passes
independent review.

## Independent gate

The first synthesis review returned HOLD. It found a stale first-binding capture, two dispatch
extraction paths, an incomplete invocation-seal state machine, and a false coupling between graph
success and saver quiescence. The corrected design resolves the graph only against the second live
binding, extracts every pending authority through one `finish`, defines a no-double-close seal, and
permits clean checkpointed graph errors. The reviewer then returned PASS. RED implementation is now
authorized.
