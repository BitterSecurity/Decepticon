# Rust operator RoE preflight

The existing CLI sends the original RoE JSON bytes to
`POST /_decepticon/roe/validate` and checks that the server returns their
SHA-256 digest. The Python route validates the human-readable document without
writing a workspace or approving a target. The Rust route preserves that
client contract: it limits the body to 1 MiB, checks the required document
fields and nested types, and returns the digest of the exact submitted bytes
and the engagement name. Extra document fields remain accepted.
Malformed document responses use a fixed message so submitted field values
are not echoed. The deprecated `cleanup_required` field accepts the boolean,
numeric and short string forms accepted by the Python validator.

This route does not compile an OpenShell network policy. The existing CLI
fixture and Python RoE template omit `machine_enforcement`, and preflight
success must not authorize target execution. The Rust `LocalBindingResolver`
separately requires a materialized `plan/roe.json`, compiles its
`machine_enforcement` block, and rechecks the approved bytes before admitted
operations.

## Verification status

- Source inspection compared the Python `validate_operator_roe` and `RoE`
  schema with the CLI's `validateRoe` and the checked-in CLI RoE fixture.
- Rust loopback HTTP tests cover the exact fixture hash, extension field,
  1 MiB boundary, malformed or oversized bodies, missing and malformed
  fields, nonempty authorization and target scope, and the existing
  role-purpose route. They also cover nonreflection of invalid enum values and
  legacy boolean forms. The locked focused Cargo run passed 2/2 tests on
  2026-12-07 KST; its cold compile took 5m 22s and the test body took 0.33s.
  A later source-only Clippy correction was followed by a locked focused rerun:
  2/2 HTTP tests passed in 0.17s after a 27.81s incremental compile.
  The server check finished in 2m 16s, library and server Clippy passed with
  `-D warnings`, and Rust format and diff checks passed. Independent source
  review found and verified the fix for an enum-error detail that could have
  echoed input.
- An opt-in cross-runtime test ran the actual Node.js 24 TypeScript CLI
  `/scope import candidate.json --confirm` handler against the Rust Axum
  route, without a mock validation server. It passed 1/1 in 0.30s after a
  3.77s incremental compile. The handler installed the exact fixture bytes
  into a unique temporary `plan/roe.json` and reported the existing success
  event. The test's `operator_api` Clippy target passed with `-D warnings`.
  The fixture has no `machine_enforcement`, so this verifies operator
  preflight and import only; it does not grant target access or start an
  OpenShell sandbox. A release Docker image and whole CLI/TUI app run remain
  pending.
- This work does not register the optional `vulnresearch` graphs, add bundle
  operations, change OpenShell admission or switch default Compose.
- After merging `main` at `3022d2c2dfad7deade7fd0ce8f24fb1974d7a92b`,
  Rust format and `git diff --check` passed. This source-only check does not
  replace the earlier HTTP tests or a final-image CLI/TUI run. The shared
  focused-build admission was unavailable under the prior local storage gate.
- After merging current `main` at `77981e7c69e4e3053ce9b133a8b725de4d3cc079`,
  the RoE route and CLI integration remain source-only until focused Cargo,
  Clippy, and the actual current-image CLI/TUI flow are rerun. This human
  document preflight returns validation and a digest; OpenShell still owns
  execution admission and target policy.

- The clean verification worktree merged main through Quantum compaction PRs
  #1306 and #1307 without changing the original task worktree or its `.audit`
  records. Only `CHAGELOG.md` conflicted; the RoE proposal and merged main
  entries were retained. A locked focused `operator_api` Cargo test was queued
  through the shared build coordinator on 2026-12-08 KST, but the coordinator
  refused it before compilation because C: had 4.4 GiB free, below the user's
  5 GiB threshold. Current-head Cargo, final-image, and whole CLI/TUI checks
  therefore remain pending; this PR stays draft.

- The clean verification worktree also merged main after PR #1308 at
  `75e3f1ddf7b928fa3d05ddd511999d7600badfc8`, preserving both changelog
  entries. `git diff --check` passed; no Rust source changed in this merge.
  C: measured 4.61 GiB at 2026-12-08 03:15 KST, below the current 5 GiB
  build admission. The final current-head Cargo, Clippy, image, and live
  OpenShell/CLI/TUI measurements are still required before review readiness.

- On current PR head `ba1ec33a5129ced9aadae71baba9ea5ce5a8f63a`, the
  shared-slot RAM-target focused HTTP test compiled in 2m 16s and passed
  2/2 (one opt-in Node test ignored). The immediately compiled test binary
  then ran that opt-in actual Node.js 24 CLI import path directly: 1/1 passed
  in 0.60s, including the exact-file install. A subsequent Cargo invocation
  was refused by the coordinator before compilation at 4.9 GiB C: free; the
  direct execution did not rebuild. Current-head Clippy, production image,
  and OpenShell admission remain pending.

## Latest main and CLI import replay (2026-12-13)

Merged `main` at `de17a47c` into the task branch as `18c3f6da` without
rewriting history. The route and its tests did not change in that merge.
Rustfmt and `git diff --check` passed. The locked integration target passed
the two HTTP tests (2 passed, 0 failed, one opt-in Node test ignored) after
a 1m 48s build through the shared Cargo target. The exact test binary built
by that invocation then ran its ignored Node.js 24 test directly: the real
TypeScript `/scope import candidate.json --confirm` handler called the Rust
Axum route and installed the original fixture bytes into a disposable
workspace (1 passed, 0 failed, 0.27s). The redundant queued Cargo invocation
was cancelled before it acquired the shared slot. These checks cover the
preflight and import path only; they do not measure target admission.

The full locked Rust library suite on this branch passed 381 tests with
0 failures and 6 existing environment-dependent ignores (1.55s test body
after a 27.93s rebuild). Current-head Clippy passed for the library, server
binaries, and `operator_api` integration target with `-D warnings` in 32.66s.
An independent source review compared the Python validator and actual CLI
contract and found no blocking mismatch. The default Compose service still
runs Python; a packaged Rust image, an entire CLI/TUI session, and live
OpenShell admission remain broader v3.0.0 migration gates rather than claims
from this document-preflight slice.
