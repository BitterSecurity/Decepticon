# Chat-first engagement design

- [x] Read the Principles section of poteto-mode.
- [x] Phase A: Frame the full product predicate, scope, and rigor.
- [x] Phase B: Design the workflow, compare architectures, and write the phase list.
- [ ] Phase C: Run each implementation unit as a measured experiment.
- [ ] Phase D: Append decisions and evidence to the audit trail.
- [ ] Phase E: Verify the whole product against the predicate.

Arena for the chat and sandbox architecture:

- [x] Frame the artifact and gradeable rubric.
- [x] Fan out equal briefs to two isolated candidates.
- [x] Cross-judge the completed candidates.
- [x] Pick a base with criterion scores.
- [x] Graft the strongest compatible details.
- [x] Verify the synthesized design against source contracts.

Design record: B scored 25/30 and A 22/30 in the independent review at
`.audit/chat-engagement-judge.md`. The design adopts B's two pinned
Quantum threads and one work timeline, plus A's separate approval, sandbox,
and run state and exact create-only RoE handling. The remaining phases belong
to implementation PRs and native verification, not this design PR.

Throughput checkpoint:

- Blocking first steps: trace the Quantum graph and OpenShell lifecycle, then settle the work identity and RoE state machine.
- Independent workstreams: Rust setup graph, native workspace persistence, React chat, and CLI/TUI migration have distinct files after the shared contract is fixed.
- Shared mutable state: one engagement owns its RoE, checkpoint, and sandbox identity; writers must use per-engagement paths and an explicit transition lock.
- Smallest safe decomposition: one architectural contract first, then one owner per code-coupled unit.
