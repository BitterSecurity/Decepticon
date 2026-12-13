# Rust search session lifecycle, 2026-12-13

## Scope

The Python `SearchRuntimeMiddleware.before_agent` starts a checkpointed search
session for workflows with `search_goal: verified-high`, an explicit version 2
search, or AutoHunt target selection. A new human message is a conversational
turn unless the search is explicit. The Rust coordinator previously registered
the protected checkpoint channels but did not initialize or resume a session.

The Rust `SearchCheckpointMiddleware` now applies that lifecycle at its
`before_agent` hook, after the bundled workflow is pinned. It writes the
Python-compatible `SearchSession` as a JSON string in protected state. Existing
pending sessions keep their run ID and receipt; an explicit search following a
terminal session gets a new run ID and clears the old receipt. Unsupported
policy versions and legacy workflows without a search goal leave the search
fields untouched. The work detector limits a scan to the current operator turn
and treats unknown tool calls as search work.

## Local evidence

- Base `cc67ae9d`, test-only commit `0394df09`: focused Rust graph tests
  failed 2/5 because `search_state` was absent on both ordinary and explicit
  coordinator turns. The three existing channel/reducer tests passed. The
  command was `bash scripts/dev-rust.sh --focused test -p
  decepticon-quantum-runtime --lib search::runtime::tests:: -- --nocapture`
  through the shared build slot; exit 101.
- Corrected-source focused tests, Clippy, and Rustfmt: pending final run.

## Limits

This adds session selection and resume only. It does not expose artifact/search
tools, inject the search policy into model calls, guard task dispatch or
premature final answers, materialize documents, migrate Python checkpoints, or
switch the default Compose service. Those remain in #1309 and #1254. Real
provider, CLI/TUI, and OpenShell flows are not measured by this unit.
