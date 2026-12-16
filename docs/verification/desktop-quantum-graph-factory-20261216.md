# Shared Quantum graph factory local verification

Base: `origin/main` at `2436796bfdc0ad88ceed9f416881605f9c58c4a5`.

The API registration now calls the shared specialist and coordinator builders.
The role registry loop, planning registrations, intake registration and router
remain in the API binary. No desktop caller or Start control was added.

Independent source review found that coordinator and specialists could receive
different backend, budget and sandbox notification values, and that KG ingest
could receive a second backend. The follow-up uses one `GraphBackend` for normal
tools and KG ingest, and makes the coordinator use the specialist environment's
backend, budget and notification. The no-comments review corrected the module
description from `Host-neutral` to `Shared` because some setup helpers read the
process environment.

Checks after the follow-up source changes:

- `cargo fmt --all --check`: passed.
- `git diff --check`: passed.
- `bash scripts/dev-rust.sh --focused check -p decepticon-quantum-runtime --bin server`: exited 75 before compilation again.
- Focused server graph tests: not run because the build slot did not admit compilation.

Initial focused check exited 75 before compilation: Windows C: had 2.6 GiB free
and the shared slot requires 5 GiB. This is a verification limitation, not a
passing compile result. The desktop work binding, durable event sink,
checkpoint invocation and native OpenShell run are not part of this change.
