# Linux work path publisher, 2026-12-16

This PR extracts the directory publisher from the larger provisioning proposal.
`prepare_work_paths` requires exact canonical work paths, uses held no-follow parent handles, stages owner-marked
private directories, and publishes with no-replace rename. It verifies owner,
mode, marker bytes and parent identity. `PreparedWorkPaths::recheck` compares
fresh directory handles with the held ones before the host may change work
state. An occupied or unmarked path is rejected. Other hosts fail closed.

The API accepts a host-provided owner nonce. The next PR must read it from the
SQLite work index and bind preparation, recheck and the `Interviewing` state
transition to the same work. This PR does not change the work state, approve a
target, create a sandbox or run a model.

| Local check | Result |
| --- | --- |
| `bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime --test work_path_publisher` | 4 passed: owned publication/recheck, parent substitution, marker mismatch, unmarked-path refusal, altered full paths and read-only verification mode. |
| `bash scripts/dev-rust.sh --focused clippy -p decepticon-quantum-runtime --lib --tests -- -D warnings` | Passed on Linux. |
| `bash scripts/dev-rust.sh fmt --all` and `git diff --check` | Passed. |

Linux rename and metadata semantics were exercised on the local filesystem.
The two adversarial tests failed before the fix: a foreign `WorkPaths` was
accepted and `create_missing=false` created `home/workspace`. Both pass after
exact path binding and guarding parent creation.
The tests do not simulate a power loss or prove Windows publication. The host
must still reopen and bind verified directory handles before intake; a pathname
alone is not a trusted filesystem capability.
