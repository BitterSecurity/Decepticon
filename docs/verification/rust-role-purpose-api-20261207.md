# Rust role-purpose API: local verification

This change restores the read-only role-purpose response the existing
CLI/TUI checks before a turn. The baseline Rust Quantum image returned 404 for
`GET /_decepticon/roles/decepticon/purpose`, so the client stops before calling
the model. The Python server returns `{ "role": "decepticon", "purpose":
"execution" }` for that request.

The Rust server registers a Decepticon-owned Axum router through the public
Quantum API `Setup.routes` extension. The response has a typed purpose:
`soundwave` is `planning`, `blue_cell` is `observation`, and all other names,
including `autohunt`, are `execution`. A role name must contain 1 to 128 ASCII
letters, digits, underscores, periods or hyphens; an invalid name returns 422.
The route reports purpose and does not grant a sandbox session or target access.

## Verification status

- Source inspection found `Setup.routes(axum::Router)` in published
  `quantum-agent-api` 0.0.1. The route is registered under `/_decepticon` and
  does not overlap the Quantum API's core paths.
- The `operator_api` Rust integration test passed 1/1 on 2026-12-07 KST. It sent
  HTTP requests to a local Axum listener and
  checked built-in, unknown, and invalid role responses. The first locked run
  stopped before compilation because the new direct Axum dependency required
  a lockfile update. An offline package check updated only the existing Axum
  dependency edges. The rerun used `cargo +1.100 test --manifest-path runtime/quantum-agent/Cargo.toml --locked -p decepticon-quantum-runtime --test operator_api` and passed.
- The locked server binary check passed. Library Clippy with `-D warnings`,
  `cargo +1.100 fmt --manifest-path runtime/quantum-agent/Cargo.toml --all -- --check`,
  and `git diff --check` passed. Cargo check, test, and Clippy used the shared
  build coordinator. The package check took 2
  minutes 53 seconds on a cold target; the test compile took 4 minutes 39
  seconds. These durations include dependency compilation and do not measure
  request latency.
- A release-image measurement has not yet run for this branch.
- The role route was merged locally with `origin/main`
  `f196dd292844fe237ae825e7ca999c2fa460c0f5`, which includes role profiles
  and public Quantum Harness 0.0.2. Merge head
  `652b12b3a1d74e7130d47cb86cae2ff7bffc0c60` passed the same locked HTTP
  test 1/1 in 56.53 seconds, the locked server check in 9.93 seconds, library
  Clippy with `-D warnings` in 7.38 seconds, and format and diff checks. These
  times include compilation or cache reuse; they are not request latency.
- The unchanged CLI/TUI has not yet sent a turn through this new route. The
  RoE validation and bundle routes still return 404 in the baseline Rust image.
  This first unit does not change OpenShell admission, the Python default
  Compose service, or checkpoint data.

Python plugins may declare a non-default purpose through `RoleRegistry`. Rust
plugin graph registration and declared purpose metadata are not yet ported, so
unknown plugin roles default to `execution` until that extension is available.
