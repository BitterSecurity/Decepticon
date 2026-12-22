# Unit 7 final correction checklist

- [x] Reproduce it yourself on the matching surface via the driver skill.
  - Legacy test-only checkpoint attachment and Resume API are present in the product module after the verified saver path became authoritative.
  - The full package gate fails because the synthetic v6 fixture leaves v9 saver triggers that reference the deliberately dropped `quantum_runs` table.
  - RED command: `bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime --test work_execution_reconciliation v6_legacy_hex_binding_is_preserved_by_v7_upgrade -- --exact --nocapture`.
  - RED result: 0 passed, 1 failed. SQLite reported `error in trigger quantum_saver_writes_no_insert: no such table: main.quantum_runs`.
- [x] Binary-search the cause.
  - The legacy API has no non-test caller. Tests were not migrated when the verified saver boundary landed.
  - The v6 fixture drops v8 run tables without first removing v9 saver objects, so it cannot represent a real v6 database.
  - Skip `why`: current exact-source and runtime evidence identify both causes in one subsystem without an unresolved history hypothesis.
- [x] Plan the fix.
  - Migrate tests to official attestation and verified Resume helpers, then delete the legacy API in the same wave.
  - Reconstruct the v6 fixture by dropping newer saver objects before removing later run-schema objects.
  - Skip `architect`: the authoritative product interface and state model stay unchanged. This removes a test-only compatibility surface and repairs a test fixture.
- [x] Verify on the same surface.
  - `work_store::quantum_run::tests::` passed 37/37.
  - `v6_legacy_hex_binding_is_preserved_by_v7_upgrade` passed 1/1.
  - All-target Clippy passed with warnings denied.
  - The full runtime package passed with zero failed targets. Its library target passed 542 tests with 16 declared environment-dependent tests ignored.
  - Native Windows and independent rereview were parent-owned gates and later passed at
    `b41b1495`.
- [x] Stage the commits so the failing repro lands before the fix in git history.
  - The fixture failure is already executable on the exact base. For source-only dead API removal, the closest regression is the affected runtime test surface plus a source search proving no legacy symbols remain.
- [x] Run Opening a PR.
  - Skip publication in this writer. Parent owns integration, independent review, Entire and PR lifecycle.
