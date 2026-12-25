# Native Windows work path publication

This change moves the Windows work path publisher from PR #1401 onto the
current Rust work store. It publishes separate owner-marked workspace and
trusted-state directories under held no-follow path handles. It uses a
no-replace rename for each final work path. A valid marker allows an
interrupted publication to resume; an occupied or tampered path moves the
work to `NeedsAttention`.

An already `Interviewing` work takes a verification-only path. It opens and
checks the existing workspace parent without creating it. The new regression
test removed that parent after publication. Before the fix, the native test
failed at `assertion failed: !workspace_parent.exists()`. After the fix, it
passed and the work moved to `NeedsAttention`.

## Local verification

The source worktree started from `main` `8d18e89c`. Native tests ran with
Windows Cargo 1.100.1 through `with-build-slot` against
`C:\Users\<user>\AppData\Local\decepticon-quantum-target`.

| Check | Result |
| --- | --- |
| Native `--test work_store_windows` | 6 passed, including occupied path, junction, marker recovery, separate work paths, and the deleted-parent regression. |
| Native `--test work_store_private_windows` | 5 passed. |
| Native `--test work_store` | 9 passed. |
| Native `--lib work_store::provisioning::windows` | 2 passed: private path recovery and the no-replace rename primitive. The test build reported an unrelated dead-code warning for `references::fetch::Git::at`. |
| Linux `bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime --test work_state_transition` | 4 passed. |
| Linux `bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime --test work_store` | 11 passed. |
| Linux `bash scripts/dev-rust.sh --focused clippy -p decepticon-quantum-runtime --lib --tests -- -D warnings` | Passed. |
| Native Windows `cargo.exe +1.100 clippy --locked --lib -- -D warnings` through `with-build-slot` | Passed. |
| `bash scripts/dev-rust.sh fmt --all -- --check` and `git diff --check` | Passed. |

The tests used disposable local Windows directories. They did not run the
desktop installer, live OpenShell, intake, RoE approval, or a sandboxed agent.
The held handles protect publication and the state transition. Intake must
reopen and validate paths before it can trust them for execution.
Independent source review found no merge blocker and did not rerun tests.
