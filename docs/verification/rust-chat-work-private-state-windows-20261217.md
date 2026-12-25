# Native Windows private work state

The Rust host store opens each existing home-path component through a held
handle that rejects reparse points. It keeps those handles for the store's
lifetime. It preserves an existing home ACL, creates missing home parents with
a private ACL, and protects `state`, `state/engagements`, and the SQLite index
for the current user and SYSTEM. It rejects a hardlinked index or existing
`-wal`, `-shm`, and `-journal` sidecar before SQLite opens the index.

This change moves the Windows-specific part of PR #1397 onto current `main`.
The earlier branch also contained work store changes that have since merged.
The host store remains outside the future sandbox-mounted workspace. This
change does not publish Windows work paths or grant intake or execution.

## Local verification

Source worktree: `decepticon-chat-work-windows-private-state-v2` based on
`main` `99c16dbe`. Native Cargo target:
`C:\Users\<user>\AppData\Local\decepticon-quantum-target`.

| Check | Result |
| --- | --- |
| Linux `bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime --test work_store` | 11 passed. |
| Native Windows `cargo.exe +1.100 test --locked --test work_store_private_windows -- --nocapture` through `with-build-slot` | 5 passed, including ACL and hardlink checks. |
| Native Windows `cargo.exe +1.100 test --locked --test work_store -- --nocapture` through `with-build-slot` | 9 passed, including migration and concurrent open. |
| Native Windows `cargo.exe +1.100 test --locked --lib work_store:: -- --nocapture` through `with-build-slot` | Compiled; 0 matched the filter because work store tests now live in integration test files. It reported an unrelated `references::fetch::Git::at` dead-code warning. |
| Linux `bash scripts/dev-rust.sh --focused clippy -p decepticon-quantum-runtime --lib --tests -- -D warnings` | Passed. |
| Native Windows `cargo.exe +1.100 clippy --locked --lib -- -D warnings` through `with-build-slot` | Passed. |
| `bash scripts/dev-rust.sh fmt --all -- --check` and `git diff --check` | Passed. |

The native tests used disposable local directories on Windows. They did not
run a Tauri installer, a live OpenShell sandbox, or a Windows work-path
publisher. The Windows host index is protected; publication and execution
remain separate gates.

Independent source review found no merge blocker. Existing SQLite sidecars
are checked before open, but their handles are not retained because SQLite
may remove them on close. This does not claim protection from a hostile
process running as the same Windows user after the preflight.
