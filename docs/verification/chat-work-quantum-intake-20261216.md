# Work-owned Quantum intake verification, 2026-12-16

Source branch: `feat/chat-work-quantum-intake`.

Implemented source path: the private `work_server --stdio` builds the existing
tool-free `decepticon_intake` graph from the Decepticon role model catalog when
model environment variables are present. Provisioning starts the first saved
turn; subsequent sends return immediately and run in the child. SQLite schema
v3 binds one logical intake conversation to the work and persists running,
completed, blocked and uncertain turns. Startup changes interrupted running
turns to uncertain and resumes pending turns only. The renderer polls while a
turn is pending/running and shows the saved assistant response.

Checks run locally:

- `cargo +1.100 fmt --all -- --check`: passed.
- Desktop `npm run typecheck -w clients/desktop`: passed using temporary
  `node_modules` symlinks to the existing `decepticon-chat-work-ui` worktree;
  the symlinks were removed immediately afterward.
- `git diff --check`: passed.

The new fake-model and restart tests are written but **not run**. Cargo
build/check/test and native Windows package/real model QA require the shared
build slot; C: had 4,129,554,432 bytes free, below its 5 GiB floor. No installer
or live model response is claimed by this record. In-app model setup, RoE
proposal/approval, findings and sandbox execution remain unimplemented.
