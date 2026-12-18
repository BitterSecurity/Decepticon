# Rust workspace backup port verification

This source port starts from remote `main` at `5b1cca5c2dbef5227897b6fb59da6e09096ec37b`. It adds the opt-in `workspace_backup` binary and Python v1 interoperability checks from PR #1455. Both source files have the same Git blob IDs as the reviewed PR head `4676effa8f6e0d7897adf90c42753fe6d08b9899`.

The utility backs up stopped workspace files. It does not copy checkpoints or databases, change the runtime default, or implement a live migration. Use a trusted destination parent and keep the input paths stable while it runs.

| Local check, 2026-12-17 | Result |
| --- | --- |
| `cargo fmt --manifest-path runtime/quantum-agent/Cargo.toml --all --check` | Exit 0. |
| `python3 -m py_compile tests/ci/verify_workspace_backup_rust.py` | Exit 0. |
| `git diff --check` | Exit 0. |
| `ruff check` and `ruff format --check` | Not run; Ruff is not installed in this worktree environment. |

The old PR reports a macOS arm64 binary build and ten Python interoperability plus two Rust failure tests. Those results do not establish Linux behavior at this current-main source head. Before this port is ready for review, build through `scripts/dev-rust.sh`, run its Rust bin tests and `python3 -B tests/ci/verify_workspace_backup_rust.py -v` on a disposable Linux filesystem, and record the resulting binary and platform. Include invalid UTF-8 paths, interruption cleanup, and competing destinations in the observed cases. The shared build slot currently reports Windows C: below its 5 GiB floor, so this port claims no Linux compile or runtime result yet.
