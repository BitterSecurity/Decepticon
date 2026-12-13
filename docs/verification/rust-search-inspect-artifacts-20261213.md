# Rust search artifact inspection, 2026-12-13

## Scope

This ports Python `inspect_artifacts` to a read-only Quantum coordinator tool.
It reads `artifact_registry` from the protected graph checkpoint. The model
sees the tool only when a valid `SearchSession` exists and the selected search
policy is absent or version 2. The tool wrapper and tool body reject direct
calls outside that session. External graph input cannot set the protected
registry or session.

The result is a JSON string. With no UUID it contains `information_log` and a
compact `documents` list. A selected artifact UUID returns its full registry
record; the information-log UUID returns its projection when available.
Malformed UUIDs and missing documents return tool errors. The source fixture
with a Unicode title and nested metadata was recorded from the Python
artifact implementation.

## Local evidence

- Base `a4cf1307`: a test-only coordinator graph call failed because
  `inspect_artifacts` was absent from the model tool list. This was the
  expected RED result (1 failed, 449 filtered); `scripts/dev-rust.sh`
  acquired the shared slot and used the Git-common target.
- Final focused, full library, and Clippy results: pending. During source
  implementation C: free was about 5.08 GiB, only 82 MiB over the operator's
  5 GiB build floor, so no additional Cargo job was admitted.

## Limits

This is read-only registry inspection. The Rust runtime does not yet create,
edit, commit, or publish artifacts, or enforce the remaining Python search
contract. It does not migrate Python checkpoints, switch the default Compose
service, or establish CLI/TUI and provider-backed parity. Those remain in
#1309 and #1254.
