# Quantum run ownership Unit 6

- [x] Frame: trace current WorkStore, exact runtime, Quantum graph, checkpoint dependencies, and stale PRs.
- [x] Fan out: produce two independent architecture candidates from the same grounding.
- [x] Cross-judge: score both candidates against the fixed rubric.
- [x] Pick: select the smallest extensible ownership model.
- [x] Graft: integrate only stronger invariants from the losing candidate.
- [x] Verify: review the synthesized state machine against current main and crash/concurrency cases.
- [x] Throughput checkpoint, blocking first steps: accepted architecture, exact base, Entire trail, and focused v7 baselines precede production edits.
- [x] Throughput checkpoint, independent workstreams: none during implementation because schema, typed transitions, and startup recovery share one invariant set.
- [x] Throughput checkpoint, shared mutable state: one writer owns the implementation worktree; architecture and correctness reviewers remain read-only.
- [x] Throughput checkpoint, smallest safe decomposition: one writer implements RED then GREEN because splitting migration and typed CAS would create an unverifiable intermediate schema.
- [ ] TDD RED: commit observable failing ownership and restart tests.
- [ ] Implement: add the accepted schema and typed WorkStore boundary.
- [ ] Verify implementation: focused Linux, Windows, live process, and full applicable gates.
- [ ] Review and ship: independent correctness and no-comments reviews, Entire trail, ready PR, guarded merge, mechanical changelog PR.

