# Admitted Rust scanner tool verification

This document records the local check for the proposed Quantum `scan_shard` adapter. It does not qualify a release.

## Scope

The adapter reads `workspace_path` from Quantum state and requires a canonical engagement path below `/workspace`. It checks that `root` is that path or a lexical child. This check binds the tool argument to the selected workspace. OpenShell admission and policy enforce access in the workload.

Each valid call resolves the current admitted session and sends `/usr/local/bin/decepticon-sandbox-scanner` through `/execute`. It checks the exit code, truncation flag, and JSON response. The tool uses the existing Quantum untrusted-output middleware. The production role registry has no `scan_shard` registration in this change.

## Local checks

Run from `runtime/quantum-agent` with `CARGO_TARGET_DIR=/dev/shm/decepticon-scanner-ranker-target`, `CARGO_PROFILE_DEV_DEBUG=0`, and `CARGO_INCREMENTAL=0`:

| Check | Command | Result |
| --- | --- | --- |
| Format | `cargo +1.100 fmt --all -- --check` | Passed. |
| Final scanner tests | `bash /home/catow/.local/bin/with-build-slot --focused cargo +1.100 test --locked sandbox_scanner::tests --lib` | 4 passed, 0 failed. |
| Library tests | `bash /home/catow/.local/bin/with-build-slot --focused cargo +1.100 test --locked --lib` | 297 passed, 2 ignored, 0 failed. Includes four scanner tests and existing `web::tests`. |
| Library and test Clippy | `bash /home/catow/.local/bin/with-build-slot --focused cargo +1.100 clippy --locked --lib --tests -- -D warnings` | Passed. |

The scanner tests call a real Quantum graph with a test model and a fake `SessionRequest` transport. They check `/execute` arguments, shell quoting, invalid paths before resolution, resolution on each call, response errors, and the untrusted-output wrapper. They do not run an OpenShell sandbox or read target files.

## Remaining integration

The current sandbox image does not contain `decepticon-sandbox-scanner`. A later change must package the binary and register the tool in the plugin graph. That change needs a real admitted OpenShell run and CLI/TUI flow measurement before claiming parity with the Python runtime.

The root check is lexical. The scanner follows a symlink used as its root, so the admitted image and OpenShell filesystem policy must be measured with a cross-workspace symlink before enabling the tool. Invalid shard arguments currently produce a Quantum tool error instead of the Python scanner's `{ "error": ... }` JSON response; decide that compatibility detail during the end-to-end parity check.
