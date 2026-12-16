# Work run event ledger local verification

Source branch builds on `dc328f5e`, which combines latest `origin/main` `2436796b`, guarded work binding and the shared Quantum graph factory.

The focused test source covers persisted pagination across reopen, cross-work and generation isolation, rejection after a claim enters attention, and migration of a v8 index to v9.

- `cargo fmt --all --check`: passed.
- `git diff --check`: passed.
- `bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime work_store::run_event::tests`: exited 75 before compilation; C: had 2.5 GiB free and the shared slot requires 5 GiB.

The test outcomes and Rust compilation remain unverified. Do not mark the PR ready on these checks alone.

No native Start, Quantum stream adapter, SQLite checkpoint saver, findings UI or real OpenShell run is connected by this unit.
