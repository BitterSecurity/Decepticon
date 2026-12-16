# Rust chat work path provisioning, local verification

This unit advances a host-owned work from `Provisioning` to `Interviewing` only
after `workspace/<id>` and `state/engagements/<id>` exist with matching work
markers. The workspace marker is a consistency check, not execution authority.
The trusted state directory remains outside the mountable workspace.

The work index migrates the previous unversioned SQLite schema to version 1.
The migration preserves each work and first message, retains the foreign key,
adds an owner nonce and converts an old `Interviewing` row without verified
paths to `NeedsAttention`. Future schema versions fail closed.

On Linux, the store opens the home and both parent directories with no-follow
directory handles. Stage creation, marker creation, no-replace rename, and
verification are relative to held handles. The store stages each private
directory with a flushed marker, publishes it with `RENAME_NOREPLACE`, and
syncs the parent directory. Before `Interviewing`, it reopens the current
parent paths and compares directory identities with the held handles. A retry
accepts a final path only when its marker matches the work ID, nonce and path
kind. An absent path can be completed; an existing unexpected directory or
symlink moves the work to `NeedsAttention` without replacing it. An existing
launcher-created `workspace` parent at mode 0755 is kept; new work directories
use mode 0700. A crash before
publication may leave a `.creating-*` directory, which is not adopted as a work.
Linux verification opens the directory and marker with no-follow file
descriptors. It requires the service's effective user ID, mode 0700 on the
directory and mode 0600 on the marker. A parent writable by other users is
rejected. The permission regression test changes a published work directory
to 0777 and a separate marker to 0666; both become `NeedsAttention`. A parent
substitution test moves the held workspace parent and replaces its pathname
with a symlink to an owned directory; the identity recheck rejects it and the
work becomes `NeedsAttention` without writing to the alternate directory.

## Local checks

- `bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime work_store --lib`: 17 passed, 0 failed. The tests cover v0 data and foreign-key preservation, concurrent schema creation, interrupted path publication, existing and symlinked final paths, actual no-replace rename behavior, changed path permissions, and parent substitution.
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
`Interviewing` records a completed transition, not an enduring path grant.
The later intake admission must reopen and bind verified directory handles;
a path string can change after this check. These tests do not prove that
later use of the workspace is race-free.
