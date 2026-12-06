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
  echoed input. The release Docker image and live CLI flow are pending.
- This work does not register the optional `vulnresearch` graphs, add bundle
  operations, change OpenShell admission or switch default Compose.
