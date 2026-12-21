# Execution intent and OpenShell admission

- [x] Frame: define the design artifact and six gradeable criteria.
- [x] Fan out: obtain two independent current-main designs.
- [x] Cross-judge: score both designs against the same rubric.
- [x] Pick: choose the design with one owner per state and the smallest safe API.
- [x] Graft: incorporate only coherent strengths from the losing design.
- [x] Verify: trace the synthesized sketch against current code and old #1540 behavior.
- [x] Commit RED behavior and migration tests before implementation.
- [x] Record the pinned OpenShell 0.1.12 workspace name limit and corrected deterministic name.
- [x] Unit 1: migrate v5 to v6 and persist an immutable intent with a pending reconciliation seed.
- [x] Correct Unit 1 review failures: trusted two-sample UTC, product-owned OCI image, binding receipt schema, exact trigger/FK verification, orphan detection, and held-handle RoE verification.
- [x] Prove exact replay after expiry with the injected clock and a changed product image.
- [ ] Implement execution intent and admission in ordered verifiable units.
- [ ] Run focused, full, native Windows, OpenShell, independent review and PR gates.
