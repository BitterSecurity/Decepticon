# Quantum saver Unit 7 review correction

- [x] Reproduce it yourself on the matching surface via the driver skill.
- [x] Binary-search the cause until one mechanism survives.
- [x] Plan the fix with two concrete architecture shapes and select one.
- [ ] Verify on the same surface that each original reproduction now passes.
- [ ] Stage each failing regression before its production fix.
- [ ] Run Opening a PR after independent re-review and native qualification.

Confirmed mechanisms at `c26ce3a8`:

- A borrowed dispatch capability permits two prepared savers to become runnable for one attempt.
- Raw SQL hashes bytes without proving that the official saver can decode them.
- Migration infers v9 ownership from a caller-controlled historical `saver_kind` string.
- `register_put` overwrites `PendingPut` and `Committed` states instead of rejecting re-put.
- The Resume wrapper consumes the recovery capability before dispatch and activation succeed.

Next: commit one focused failing test unit per behavior, then implement Shape A and official readback.
