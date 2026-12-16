# Feature playbook — desktop repeat run

- [x] Trace the affected subsystem.
- [x] Architect the shape and choose explicit run history.
- [x] Throughput checkpoint: blocking first steps are latest-main/worktree and contract sketch; independent workstreams n/a because run state crosses store, coordinator, bridge and UI; shared mutable state stays in one exclusive writer worktree; one owner is the smallest safe decomposition.
- [ ] Delegate code writing to one exclusive owner.
- [ ] Verify on store, bridge, and rendered desktop surfaces.
- [ ] Rebase into small ordered commits and stack follow-up.
- [ ] Interrogate if design is contested; n/a until review raises a contested boundary.
- [ ] Open PR with changelog and measured evidence.
