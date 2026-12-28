# Quantum Agent #55 consumer pin, 2026-12-28

The Decepticon runtime selects Quantum Agent 0.0.5 from immutable upstream
commit `99b31c2fd208fe1a0698f0816fdffe507bca2af3` (PR #55). Its Git tree is
`2c60629e7fbfcc222d32a1d3a67d9731a944316a`. The six direct Quantum
dependencies in `Cargo.toml` and `Cargo.lock` resolve to that commit. The old
0.0.1 vendor snapshot is removed because Cargo no longer compiles it. The
Python checkpoint migrator's three Quantum dependencies and its separate lock
file resolve to the same commit. The Work
inventory retains every non-vendor path from the 137-entry main inventory,
including the time-window and runtime-authorization sources. It now has 65
entries. Three entries hash the contract file and Cargo manifests. `build.rs`
checks the six direct runtime dependencies and their lockfile Git revisions.
It checks the recorded tree OID's length, but does not fetch or verify that
Git tree. The separate fetched-repository command below verifies the OID.

The checked-in manifest pin changes from `6bec3291e40eaeef02c056e6fa498c55339d6a8735a29db810437f13c21d05a7`
to `b41fc39ffe8c40c58d41b41ce5fbaf8ab0fd115afbf89a916d3d3dc8d68724f4`.
`SupportedWorkGraph::resolve` still admits only the compiled exact pin. No
historical pin alias or stored-run rewrite is present.

## Measured static checks

- Fetched Decepticon `origin/main` at `df5e9ca7c0675e2d86ae864734103cab99f3c05d`
  and Quantum Agent `origin/main` at the commit above.
- `git rev-parse 'origin/main^{tree}'` in the fetched BitterSecurity Quantum
  repository returned `2c60629e7fbfcc222d32a1d3a67d9731a944316a`.
- `cargo metadata --no-deps --locked --offline` exited 0.
- `rustfmt --check --edition 2024 runtime/quantum-agent/build.rs` exited 0.
- Independently recomputed all 65 inventory file SHA-256 values, seven group
  revisions, canonical manifest hash and the new pin. All matched.
- Compared the six direct package versions, Git URLs and revisions in
  `Cargo.toml` with their resolved `Cargo.lock` records. All matched.
- Compared the migrator's three direct Quantum packages with its separate
  `Cargo.lock`. All resolved to the same 0.0.5 Git commit.
- `git diff --check` exited 0.

## Measured Rust checks and remaining release gates

The hosted Rust Quantum check at PR head `37dd5d08` passed formatting and
all-targets check, then failed one library test: `misrouted_backend_response_cannot_record_wrong_file`
(1326 passed, 1 failed, 32 ignored). Its synthetic sandbox listing omitted
`is_symlink`, which Quantum Agent 0.0.5 requires. The test stopped before the
misrouted download response it was meant to check. The fixture now supplies
`is_symlink: false` and counts download calls to verify that it reaches the
intended boundary. At corrected PR head
`783e4c33538564a4a4a95fd508c476b2a0f55770`, local
`DECEPTICON_BUILD_SLOT=/home/catow/.local/bin/with-build-slot bash
scripts/dev-rust.sh --focused check -p decepticon-quantum-runtime` exited 0
in 29.12 seconds. The corresponding focused `test -p
decepticon-quantum-runtime --lib` exited 0: 1,327 passed, 0 failed, 32
ignored; the test process finished in 144.42 seconds. The corrected misrouting
fixture passed in that run. The shared Git-common Cargo target and dev/test
profiles were used. The branch was subsequently rebased to `main`
`ba6d5c755d576b77e8812de8c835fb4384406c32`; a tree comparison found
no changes under either Rust runtime or migrator directory between the tested
and rebased heads. This is local Rust proof for the tested code, not an
installed-product or PostgreSQL recovery test.
The fixture failure is tracked in [issue #2089](https://github.com/BitterSecurity/Decepticon/issues/2089).

No local Docker image build was run at this head. Windows C: free space rose
from about 5.3 to 17.3 GiB after generated native Cargo intermediates were
compressed and other possible delayed host reclaim; the causal share is
inconclusive. Exact-head hosted Docker and Windows checks need separate
results. Fresh Work start/restart,
PostgreSQL migration, installed upgrade, and previous-production WorkV1
checkpoint continuation remain unverified. Issue #2044 records that the only
retained paused old-pin checkpoint came from a test-injected StateGraph, not
the production WorkV1Builder. The old pin stays unsupported. Quantum Agent
issue #56 leaves dev-state import errors and absolute ordinals unqualified as
a backup or Decepticon #2034 migration path.
