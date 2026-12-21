# Feature playbook: execution reconciliation Unit 3

- [x] Trace the affected subsystem.
- [x] Architect the shape and record the accepted sketch.
- [x] Throughput checkpoint.
  - [x] Blocking first steps: current remote main confirmed, pinned OpenShell
    proto and SDK behavior read, baseline execution-intent tests passed 14/14,
    retained gateway health observed.
  - [x] Independent workstreams: architecture review is read-only and parallel;
    implementation is code-coupled and remains one exclusive writer.
  - [x] Shared mutable state: SQLite state transitions and OpenShell mutation
    code serialize in one writer worktree. Reviewers stay read-only.
  - [x] Smallest safe decomposition: one owner implements store CAS, boundary,
    and composition because splitting them would duplicate the persisted
    attempt and receipt contract.
- [x] Delegate code-writing to the exclusive implementation owner.
- [x] Add failing-first store and boundary behavior tests.
- [x] Implement the typed claim, raw OpenShell boundary, and receipt commit.
- [x] Run focused Linux tests, fmt, diff check, and Clippy.
- [x] Run the retained pinned OpenShell live create/replay/bind/cleanup proof.
- [x] Run native Windows affected tests and request-construction coverage.
- [x] Rebase or integrate as small ordered RED and GREEN commits.
- [ ] Run independent correctness and no-comments review at the exact head.
- [ ] Open a ready Entire-linked PR with measured evidence.
- [ ] Babysit exact-head hosted status without treating queued jobs as passed.
- [ ] Ship only the reviewed head, confirm remote main, then sync CHAGELOG.
