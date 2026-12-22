# Quantum invocation Unit 8

- [x] Frame: inspect current run/saver/Quantum contracts and relevant Draft PRs.
- [x] Fan out: produce at least two independent architecture candidates.
- [x] Cross-judge: score candidates against the six grounding criteria.
- [x] Pick: select the smallest design with one authority owner.
- [x] Graft: incorporate only coherent strengths from losing candidates.
- [x] Verify: independently review the synthesized design before RED implementation.
- [x] RED: prove current observation commit authority gap.
  - [x] `157a19a4` fails at the intended boundary with
    `no such table: quantum_observation_commits`; fixture creation, dispatch, observation and
    reopen all reached that boundary first.
  - [x] Add cancellation and final-selection behavior failures before their corresponding GREEN
    implementation.
- [x] GREEN: implement the accepted invocation and event translation contract.
- [x] Re-open composition: reject unreachable dead-code completion and trace production owners.
- [x] Sketch two production composition shapes and accept one-owner `WorkQuantumRuntime`.
- [x] RED: production route, private pin, exact input, changed-binding and event-read behavior.
- [x] GREEN: binding-scoped standard graph catalog and shared Work invocation route.
- [ ] Qualify: focused/full Linux, live OpenShell, native Windows, independent reviews and ready
  PR.
  - [x] Focused and full Linux gates pass.
  - [x] Production `work_server` invokes the canonical graph through a live OpenShell binding; the
    test harness verifies and removes the owned sandbox and workspace.
  - [ ] Native Windows gates pass.
  - [ ] Independent correctness and no-comments reviews pass on the publication head.
  - [ ] Entire publication and a ready PR are complete.

## Feature playbook

- [x] Trace the affected subsystem.
- [x] `architect` for the shape.
- [x] Write the throughput checkpoint as four todo items.
  - [x] Blocking first steps. Gate implementation on independent architecture PASS.
  - [x] Independent workstreams. `n/a: migration, run authority, saver typestate, and invocation
    owner form one code-coupled state machine. Reviews remain independent.`
  - [x] Shared mutable state. Give the writer one exclusive worktree and keep the design worktree
    read-only while the writer holds it.
  - [x] Smallest safe decomposition. Use one writer because splitting these authority types would
    create two branches that both modify migration, `quantum_run.rs`, and `quantum_saver.rs`.
- [x] Delegate code-writing to a subagent with a specific scope and its own worktree.
  - [x] Exclusive writer: `feat/rust-quantum-graph-invocation-writer-20261222` in
    `/home/catow/GIT/decepticon-rust-quantum-graph-invocation-writer-20261222`.
- [ ] Verify on the matching surface.
- [x] Rebase into small, ordered commits. Stack follow-ups.
- [ ] If the design is contested, `interrogate` before shipping.
- [ ] Run Opening a PR.

## Autonomous run predicate

- [x] Unit 8 exact-head tests pass on focused and full Linux.
- [x] The live OpenShell production invocation revalidates the binding, runs the canonical graph,
  and persists redacted events; the harness verifies and removes its owned resources.
- [ ] The native Windows invocation, migration, cancellation, restart, path, and real-graph gates
  pass against the shared native target.
- [ ] Independent correctness and no-comments reviews pass on the publication head.
- [ ] The ready feature PR and its generated changelog PR merge under exact-head guards.
- [ ] Fresh remote `main` contains both reviewed trees and the next unit starts from that commit.
