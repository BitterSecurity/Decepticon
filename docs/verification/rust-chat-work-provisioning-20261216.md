# Rust chat work path provisioning, local verification

This unit advances a host-owned work from `Provisioning` to `Interviewing` only
after `workspace/<id>` and `state/engagements/<id>` exist with matching work
markers. The workspace marker is a consistency check, not execution authority.
The trusted state directory remains outside the mountable workspace.

The work index migrates the previous unversioned SQLite schema to version 1.
The migration preserves each work and first message, retains the foreign key,
adds an owner nonce and converts an old `Interviewing` row without verified
paths to `NeedsAttention`. Future schema versions fail closed.

On Linux, the store stages each private directory with a flushed marker,
publishes it with `RENAME_NOREPLACE`, and syncs the parent directory. A retry
accepts a final path only when its marker matches the work ID, nonce and path
kind. An absent path can be completed; an existing unexpected directory or
symlink moves the work to `NeedsAttention` without replacing it. An existing
launcher-created `workspace` parent at mode 0755 is kept; new work directories
use mode 0700. A crash before
publication may leave a `.creating-*` directory, which is not adopted as a work.

## Local checks

- `bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime work_store --lib`: 15 passed, 0 failed. The tests cover v0 data and foreign-key preservation, concurrent schema creation, an interrupted first path followed by reopen, an existing empty final directory, a symlinked final path, and actual no-replace rename behavior.
- `bash scripts/dev-rust.sh --focused clippy -p decepticon-quantum-runtime --lib -- -D warnings`: passed.
- `bash scripts/dev-rust.sh fmt --all -- --check`: passed.
- `git diff --check`: passed.

No native Windows path publication was implemented or tested. Non-Linux
creation fails closed until a no-replace publication and path validation API
is qualified there. The Linux tests simulate interruption and reopening; they
do not power-kill a live process or prove crash persistence on every filesystem.
They also do not test a mounted OpenShell sandbox, agent shell access, RoE
approval, model calls or the installed desktop flow. The shared service still
needs one writer owner before multiple clients use this index.
