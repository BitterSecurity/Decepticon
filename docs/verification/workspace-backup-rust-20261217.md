# Rust workspace backup port verification

This source port starts from remote `main` at `5b1cca5c2dbef5227897b6fb59da6e09096ec37b`. It adds the opt-in `workspace_backup` binary and Python v1 interoperability checks from PR #1455. Both source files have the same Git blob IDs as the reviewed PR head `4676effa8f6e0d7897adf90c42753fe6d08b9899`.

The utility backs up stopped workspace files. It does not copy checkpoints or databases, change the runtime default, or implement a live migration. Use a trusted destination parent and keep the input paths stable while it runs.

| Local check, 2026-12-17 | Result |
| --- | --- |
| `cargo fmt --manifest-path runtime/quantum-agent/Cargo.toml --all --check` | Exit 0. |
| `python3 -m py_compile tests/ci/verify_workspace_backup_rust.py` | Exit 0. |
| `git diff --check` | Exit 0. |
| `ruff check` and `ruff format --check` | Not run; Ruff is not installed in this worktree environment. |

The old PR reports a macOS arm64 binary build, ten Python interoperability
tests, and two Rust failure tests. During the source port, the shared build
slot reported Windows C: below its 5 GiB floor, so Linux execution was deferred.

## Linux qualification on 2026-12-18

Measured on `44de158af8da554430068fa828e9f6e57c8a4397` as a non-root user on
Linux x86_64 with an ext4 filesystem, Rust 1.100.1, and Python 3.14.8. The
tests used disposable directories in the worktree. The debug
`workspace_backup` ELF used for the interoperability tests had SHA-256
`0331aa9bfb013af04994131752009da76c59a0e69b5ec9ce6b2807445563deb7`.

| Local command | Observed result |
| --- | --- |
| `scripts/dev-rust.sh +1.100 fmt --all --check` | Passed. |
| `scripts/dev-rust.sh +1.100 test --locked --bin workspace_backup` | 2 passed. Injected errors covered cleanup before publication and reporting a parent flush failure after publication without overwriting the result on retry. |
| `scripts/dev-rust.sh +1.100 build --locked --bin workspace_backup` | Built the Linux x86_64 CLI. |
| `python3 -B tests/ci/verify_workspace_backup_rust.py -v` | 10 passed against the compiled Rust CLI and the Python V1 utility. |

The two CLIs produced byte-identical V1 manifests. Each restored the other's
bundle with file bytes, mode bits, and nanosecond modification times intact,
including a filename containing an invalid UTF-8 byte. The Rust CLI rejected
corrupted bundle contents and unsafe paths. Competing backups produced one
valid destination, and a destination created after preflight kept its inode
and contents. SIGINT exited 130, cleaned the private staging directory, and
allowed a successful retry. The competing backup, late destination, and SIGINT
cases each passed five additional runs.

This qualifies offline workspace file backup and restore on the measured Linux
filesystem. Checkpoint and database migration and end-to-end rollback remain
separate gates under [#1254](https://github.com/BitterSecurity/Decepticon/issues/1254).
