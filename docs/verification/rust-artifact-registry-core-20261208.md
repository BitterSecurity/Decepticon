# Rust artifact registry core verification

Measured on 2026-12-08 KST from the isolated `feat/quantum-artifact-registry-core`
branch, based on Decepticon `main` `7dc600e21ab1c95def03165ef12342174da5e8f2`.
The Rust module is a pure state and rendering port. It is not registered in
the Quantum graph and cannot publish files or migrate checkpoints yet.

## Reference measurement

The source checkout's actual Python `artifacts/models.py` and `render.py`
modules were loaded with Pydantic 2.11.7 without starting the legacy agent
package. `ArtifactDraft.model_validate` parsed the raw numeric JSON fixture;
`ArtifactRegistry.model_validate` parsed the committed registry fixture;
`canonical_content` and `render_artifact` generated the reference outputs.
All four comparisons against `artifact_numeric_cases.json` passed:

| Comparison | Result |
| --- | --- |
| Full canonical UTF-8 bytes | Pass |
| Canonical SHA-256 | Pass |
| Full Markdown bytes | Pass |
| Markdown SHA-256 | Pass |

The raw fixture includes exponent thresholds, negative zero, integers above
`u64::MAX` and below `i64::MIN`, and overprecise decimal lexemes. The Rust
test reads the same raw JSON so that the parser behavior is exercised, not
only values already rounded by Python.

The actual Python `artifacts/registry.py` transitions were also replayed with
the fixture's fixed UUIDs. Full model dumps matched all six stored stages:
created, committed, renamed draft, renamed commit, reporter edit, and pinned
linked creation. This verifies the reference fixture against current Python
source; it does not establish that the Rust implementation passes its tests.

Four direct Pydantic `model_validate` probes rejected an unpaired pinned
link, a finding without severity, an empty title, and an empty actor. The
Rust decode-boundary patch routes `ArtifactLink`, `ArtifactDraft`, and
`ActorContext` through their existing validators during deserialization;
negative Rust tests cover these inputs, an invalid hash, and a malformed
nested registry. Independent static correctness and no-comments reviews
passed. These Rust tests have not executed yet.

## Pending Rust gates

`cargo +1.100 fmt --all -- --check`, locked offline Cargo metadata, and
`git diff --check` passed. An independent static review found and then
rechecked fixes for nested schema constraints, float formatting, and wide
integer preservation. This is not a Rust test or runtime pass.

The shared build coordinator requires at least 5 GiB free on Windows C:.
The last measured free space was 4.83 GiB, so Cargo check, focused tests,
full library regression, and Clippy have not run on this branch. Both
`serde_json/preserve_order` and `arbitrary_precision` are crate-wide feature
changes; the full library suite and representative API serialization must
pass before this branch can be offered as a ready PR. Real model, OpenShell,
CLI/TUI, and checkpoint import/resume parity remain v3.0.0 gates.
