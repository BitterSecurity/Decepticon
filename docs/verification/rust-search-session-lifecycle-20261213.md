# Rust search session lifecycle, 2026-12-13

## Scope

The Python `SearchRuntimeMiddleware.before_agent` starts a checkpointed search
session for workflows with `search_goal: verified-high`, or when the caller
selects search policy version 2. Within an eligible workflow, an explicit run
ID or AutoHunt target selection activates the search turn. A new human message
is otherwise conversational. The Rust coordinator previously registered
the protected checkpoint channels but did not initialize or resume a session.

The Rust coordinator now composes the search lifecycle into the existing
`WorkflowMiddleware.before_agent` hook after the bundled workflow is pinned.
`SearchCheckpointMiddleware` still owns the protected channels. This writes the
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
- An initial implementation added a separate search `before_agent` graph
  node. Its focused suite passed 10/10, but the full library run failed two
  existing tests with `GraphRecursionError` at the default 25-step limit:
  `agent::tests::coordinator_delegates_parallel_specialist_calls` and
  `opplan::update::tests::graph_updates_status_and_persists_each_revision`.
  The test binary reproduced the latter alone. Quantum counts the extra
  middleware hook node toward recursion. The implementation now composes
  search updates into the existing workflow hook without adding a graph node.
- On merged main `0d601782`, the focused search runtime suite passed 10/10.
  A full library run with the same-node design passed both previously failing
  recursion tests but had one unrelated CVE cache request-count assertion fail
  under its 20 ms timeout (432 passed, 1 failed, 15 ignored). The final
  no-clone source then passed the full library suite: 433 passed, 0 failed,
  15 ignored. Both recursion tests and the CVE cache test passed in that run.
  `bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime --lib`
  used the shared Git-common target and build slot; compilation took 2m 34s,
  tests 3.86s. The ignored tests require live services or credentials.
- Rustfmt and `git diff --check` passed. The first Clippy run with `-D warnings`
  reported one `collapsible_if` lint in the new workflow composition. After
  changing only that conditional syntax, final source `1f26e905` passed
  `bash scripts/dev-rust.sh --focused clippy -p
  decepticon-quantum-runtime --lib -- -D warnings` in 48.44s. The shared
  build slot and Git-common target were used throughout; C: remained above
  the operator's 5 GiB build admission threshold.

## Limits

This adds session selection and resume only. It does not expose artifact/search
tools, inject the search policy into model calls, guard task dispatch or
premature final answers, materialize documents, migrate Python checkpoints, or
switch the default Compose service. Those remain in #1309 and #1254. Real
provider, CLI/TUI, and OpenShell flows are not measured by this unit.
