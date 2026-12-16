# Work Quantum checkpoint verification

Base: `origin/main` at `2436796b` with the guarded work binding and run event
branches stacked above it.

`cargo metadata --offline` resolved SQLx 0.9.1 with Quantum SQLite saver 0.0.1
and rusqlite 0.37. It downgraded `libsqlite3-sys` from 0.40 to 0.35, which
falls within SQLx's declared range. This resolves dependencies; it does not
prove compilation or native behavior.

The focused source tests cover a Quantum saver checkpoint across WorkStore
reopen, thread isolation and rejection of a mismatched claimed generation.
The persistence test opens the saver directly; it does not prove that a fully
approved `WorkStore::open_checkpoint` can run a graph. Cargo test results must
be recorded after the shared build slot admits compilation. The native Windows
host, WAL contention and OpenShell execution remain unverified.

Independent source review found that `_store` was declared before `saver`, so
Rust would release the Windows no-delete guard before closing the saver. The
field order now drops the saver first. A later work host must keep the saver
inside `WorkCheckpoint`; its crate-private reference must not be cloned past
the guard's lifetime.

- `cargo fmt --all --check`: passed.
- `git diff --check`: passed.
- `bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime work_store::checkpoint::tests`: exited 75 before compilation. C: had 2.4 GiB free; the slot requires 5 GiB.
