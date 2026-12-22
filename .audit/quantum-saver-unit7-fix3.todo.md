# Quantum saver Unit 7 dispatch commit recovery

- [x] Reproduce it yourself on the matching surface via the driver skill.
- [x] Binary-search the cause. Form the candidate hypotheses, then rule them out until one survives.
- [x] Plan the fix. If it crosses a function boundary, architect first.
- [x] Verify on the same surface. The original repro now passes.
- [x] Stage the commits so the failing repro lands before the fix in git history.
- [x] Run Opening a PR. skip: the root owner integrates this isolated unit into the task PR.

The focused-fix exception does not apply because the correction changes capability ownership,
function signatures, concurrency semantics, and transaction recovery. The accepted architecture is
Shape A in `quantum-saver-unit7-fix2.md`. This checklist began with the dispatch half. The integrated
Unit 7 implementation later added the attestation half and its cancellation-safe resolver.

Data shape:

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

The pending handles are non-clone owners. Async commit and resolution borrow them mutably. A failed
commit or resolver leaves the same handle retryable. A successful extraction exhausts it
synchronously.
