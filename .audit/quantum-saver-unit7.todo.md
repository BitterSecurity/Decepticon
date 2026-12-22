# Quantum saver Unit 7

- [x] Frame: trace current WorkStore ownership, receipt schema, saver APIs, and platform path guards.
- [x] Fan out: produce at least two independent architecture candidates from the same grounding.
- [x] Cross-judge: compare candidates against the accepted rubric and reject unsafe partial answers.
- [x] Pick: select Candidate B's same-database official saver only after correcting the HOLD.
- [x] Graft: add composite manifests, resume-aware write policy, and non-runnable preparation.
- [x] Throughput, blocking first steps: qualify dependency resolution, real saver semantics,
  composite ancestry, and native same-file Windows lifecycle before production edits.
- [x] Throughput, independent workstreams: architecture candidates, cross-judge, source audit,
  and native probe ran independently; production writers wait for one accepted design commit.
- [x] Throughput, shared mutable state: one code owner will own migration, WorkStore and saver
  state-machine edits because their transaction and trigger invariants cannot be split safely.
- [x] Throughput, smallest safe decomposition: serialize schema, proxy state machine, attestation,
  resume lifecycle, then qualification as separately verified commits in one writer worktree.
- [x] Verify: independently review the accepted design and run current-main focused baselines before code.
- [x] Adopt: prove the official saver shares the protected WorkStore DB, WAL/SHM and native
  Windows close/reopen lifecycle before production code.
- [x] RED: commit failing tests for the chosen boundary.
- [x] GREEN: implement the smallest complete durable-saver unit.
- [x] Qualify: Linux full-package, focused recovery, migration and corruption gates passed;
  native Windows Quantum 38/38, private WorkStore 5/5, hard-link rejection 1/1 and all-target
  Clippy passed; independent correctness and no-comments reviews passed at `b41b1495`.
- [ ] Publish: Entire trail, ready PR, protected merge, generated changelog PR, and safe worktree cleanup.

Next: publish through Entire and the protected PR flow.
