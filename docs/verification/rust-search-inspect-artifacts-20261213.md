# Rust search artifact inspection, 2026-12-13

## Scope

This ports Python `inspect_artifacts` to a read-only Quantum coordinator tool.
It reads `artifact_registry` from the protected graph checkpoint. The model
sees the tool only when a valid `SearchSession` exists and the selected search
policy is absent or version 2. The tool wrapper and tool body reject direct
calls outside that session. External graph input cannot set the protected
registry or session.

The tool's result payload is a JSON string. With no UUID it contains `information_log` and a
compact `documents` list. A selected artifact UUID returns its full registry
record; the information-log UUID returns its projection when available.
Malformed UUIDs and missing documents return tool errors. The source fixture
with a Unicode title and nested metadata was recorded from the Python
artifact implementation. The existing Rust prompt-injection shield wraps the
successful model-visible ToolMessage in `<untrusted_tool_output>` because
document data may contain attacker-controlled text. The JSON payload inside
that envelope preserves the Python shape; the complete ToolMessage intentionally
differs from Python.

## Local evidence

- Base `a4cf1307`: a test-only coordinator graph call failed because
  `inspect_artifacts` was absent from the model tool list. This was the
  expected RED result (1 failed, 449 filtered); `scripts/dev-rust.sh`
  acquired the shared slot and used the Git-common target.
- During source implementation C: free fell below the operator's 5 GiB build
  floor. No Cargo job was admitted then. All later Rust commands used
  `bash scripts/dev-rust.sh --focused ...`, the shared full-build slot and
  the Git-common Cargo target, after measuring C: above the floor.
- The first GREEN attempt compiled but 2/16 tests failed because the graph
  expectations parsed the shielded ToolMessage as bare JSON. The implementation
  did not bypass the shield; the tests now verify its envelope and enclosed
  JSON. An internally seeded document with a forged `<system>` instruction
  checks that the existing shield still detects the injection.
- `test -p decepticon-quantum-runtime --lib search::runtime::tests:: --
  --nocapture`: 16 passed, 0 failed (1.24s, compilation 1m 45s). This covers
  an internal nonempty checkpoint list/UUID read, forged external registry and
  session input, unsupported policy, a workflow without a search goal, and
  Python-recorded projection shapes.
- First full `test -p decepticon-quantum-runtime --lib`: 438 passed, 1 failed,
  15 ignored (5.73s, compilation 1m 45s). All new tests passed. The sole
  failure was the unrelated `research::lookup::tests::warm_cve_cache_returns_when_kev_refresh_times_out`
  request-count assertion under its 20 ms timeout (observed 3, expected 4).
  That exact test passed alone, 1/1 (0.26s).
- `clippy -p decepticon-quantum-runtime --lib -- -D warnings`: passed in
  18.23s. The final full library rerun passed: 439 passed, 0 failed,
  15 ignored (1.82s, compilation 1m 05s). Both runs used the same
  source and Git-common Cargo target. Rustfmt and `git diff --check` passed.

## Limits

This is read-only registry inspection. The Rust runtime does not yet create,
edit, commit, or publish artifacts, or enforce the remaining Python search
contract. It does not migrate Python checkpoints, switch the default Compose
service, or establish CLI/TUI and provider-backed parity. Those remain in
#1309 and #1254.
