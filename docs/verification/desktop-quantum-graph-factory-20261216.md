# Shared Quantum graph factory local verification

Base: `origin/main` at `2436796bfdc0ad88ceed9f416881605f9c58c4a5`.

The API registration now calls the shared specialist and coordinator builders.
The role registry loop, planning registrations, intake registration and router
remain in the API binary. No desktop caller or Start control was added.

Checks to run at final head:

- `cargo fmt --all --check` and `git diff --check`.
- `bash scripts/dev-rust.sh --focused check -p decepticon-quantum-runtime --bin server`.
- Focused server graph tests after the build slot admits compilation.

Initial focused check exited 75 before compilation: Windows C: had 2.6 GiB free
and the shared slot requires 5 GiB. This is a verification limitation, not a
passing compile result. The desktop work binding, durable event sink,
checkpoint invocation and native OpenShell run are not part of this change.
