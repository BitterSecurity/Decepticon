# Quantum saver Unit 7 review correction

- [x] Reproduce it yourself on the matching surface via the driver skill.
- [x] Binary-search the cause until one mechanism survives.
- [x] Plan the fix with two concrete architecture shapes and select one.
- [x] Verify on the same surface that each original reproduction now passes.
- [x] Stage each failing regression before its production fix.
- [ ] Run Opening a PR after independent re-review and native qualification.

Confirmed mechanisms at `c26ce3a8`:

- A borrowed dispatch capability permits two prepared savers to become runnable for one attempt.
- Raw SQL hashes bytes without proving that the official saver can decode them.
- Migration infers v9 ownership from a caller-controlled historical `saver_kind` string.
- `register_put` overwrites `PendingPut` and `Committed` states instead of rejecting re-put.
- The Resume wrapper consumes the recovery capability before dispatch and activation succeed.

Focused result after `ae2adbdb`: 34/34 `work_store::quantum_run::tests::` passed on Linux.
Independent code review, broader gates, and native Windows qualification remain required before PR publication.
