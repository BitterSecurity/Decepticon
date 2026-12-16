# Feature playbook — desktop repeat run

- [x] Trace the affected subsystem.
- [x] Architect the shape and choose explicit run history.
- [x] Throughput checkpoint: blocking first steps are latest-main/worktree and contract sketch; independent workstreams n/a because run state crosses store, coordinator, bridge and UI; shared mutable state stays in one exclusive writer worktree; one owner is the smallest safe decomposition.
- [x] Delegate code writing to one exclusive owner.
- [ ] Verify on store, bridge, and rendered desktop surfaces. Typecheck, SQL probe, and synthetic desktop passed; Cargo, native bridge, and OpenShell remain blocked by shared slot exit 75.
- [x] Rebase into small ordered commits and stack follow-up.
- [x] Interrogate if design is contested; skip: two independent reviews agreed on the same four concrete corrections, then accepted the fixes.
- [x] Open draft PR #1452 with changelog and measured evidence. Merge-readiness remains blocked by native verification.
