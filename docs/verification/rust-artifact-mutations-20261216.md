# Rust Quantum artifact mutation verification, 2026-12-16

## Scope

This unit adds coordinator artifact create, edit, commit and publication retry
over the protected Rust checkpoint registry. The run-owned engagement backend
publishes immutable revision snapshots, current Markdown, redirects, the
information log and the registry envelope. Verifier import and search
finalization remain outside this unit; Python remains the default service.

## Recorded Python format

`runtime/quantum-agent/fixtures/artifact_registry_cases.json` records the
Python artifact registry used by existing pure Rust parity tests. Python
`ArtifactRevision.model_dump_json(indent=2)` for its committed finding has
SHA-256 `eafb3fd8a0a1727d096ae5ec84a7eb68ff90edf9b969b287e521a1f269a4611a`.
The published `ArtifactRegistry.model_dump_json(indent=2)` has SHA-256
`f885309249fceeb4dc0e986b3ed2da616f3c208f255cc7bd10434fc2eb0dd8f1`;
its compact checkpoint JSON has SHA-256
`d44fe036e432087b7c6329d1553f222cba5dc4e22d3e6cf1365f6e15e0fca669`.

`artifact_info_projection_python.json` contains a Python-committed fixed-UUID
INFO entry and Python-recorded SHA-256 values for the aggregate Markdown and
`InformationLogProjection.model_dump_json(indent=2)`. The fixture was made
with `ArtifactRegistry`, `commit`, `render_info_log` and Pydantic's
`model_dump_json`; it contains no credentials or live target data. Rust tests
compare actual publication bytes with these values.

## Hosted verification

The branch also merges parent PR #1402 at `129228ac`, including the Rust CI
gate from PR #1416. The parent head passed its all-target Rust check, 483
tests with 19 ignored, and Clippy in CI. Those results cover the parent
contract; this branch's artifact publisher requires its own exact-head run.

## Local evidence

### Latest merged-main integration

This branch merged draft PR #1402 at `864b1b1d`, which already contains the
merged `main` fixes in PR #1395 and PR #1400. The combined Rust artifact tool
suite passed 8/8 with `bash scripts/dev-rust.sh --focused test -p
decepticon-quantum-runtime --lib search::artifact_tools::tests::`. This covers
create-only revision snapshots, equal retry and conflict behavior, exact
fallback response paths, and the Python-recorded publication bytes. The
development-state server suite passed 5/5 with
`bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime --bin
server development_state_`. The transfer and workspace boundary suite passed
10/10 with `bash scripts/dev-rust.sh --focused test -p
decepticon-quantum-runtime --lib engagement_backend::tests::` on this combined
branch. This is local source verification; no live OpenShell service
was available.

### Stacked create-only publication integration

This branch now contains the regular merge of draft [PR #1402](https://github.com/BitterSecurity/Decepticon/pull/1402). The coordinator's production OpenShell graph passes its trusted `LocalBindingResolver` to the artifact publisher. For each revision snapshot, the publisher maps the run workspace, resolves the admitted binding, and calls the typed daemon `put_immutable` method. `created` and `already_identical` succeed; conflict and other error statuses fail publication. With that capability present, the snapshot path never falls back to generic upload. Development StateBackend retains its separate in-memory path.

The new snapshot test first failed compilation because the publisher contract was absent. After implementation, the create-only selection test passed 1/1 through `scripts/dev-rust.sh --focused`. The expanded equal-retry/fail-closed tests passed 2/2. A run was initially deferred by the shared coordinator with exit 75: Windows C: 3.6 GiB free (5 required), WSL: 755.1 GiB free (20 required). After measured recovery, the selected search/research library run passed 107 tests with 6 ignored; the `server` binary check and Clippy for library plus server passed with warnings denied. `cargo fmt --all --check` and `git diff --check` passed. No live OpenShell instance was available in this environment.

- At the test-only commit `92557cc5`, the coordinator graph test failed as
  expected because `create_artifact` was absent from the model tool list:
  `0 passed, 1 failed, 454 filtered`; assertion `request.tools` contains
  `create_artifact` failed.
- The first implementation compile identified an owned `CommitRequest` where
  `&CommitRequest` is required and an unnecessary `.as_str()` on `&str`.
  Both were corrected before the next test.
- `search::runtime::tests::` on the implementation source passed: 21 passed,
  0 failed, 442 filtered. This includes graph create, edit/commit, workspace
  isolation, parallel rejection and checkpoint publication retry.
- The fallback write path regression failed as expected at test-only commit
  `93208df8`: a backend write returning `/foreign` with no error was accepted.
  The fix requires the exact virtual path and rejects a missing path. The
  focused publisher suite then passed: 6 passed, 0 failed, 459 filtered.
- Before the final fallback-path correction, the full package library test
  passed: 449 passed, 0 failed, 15 ignored. The final correction has its focused
  6/6 result; the broad package rerun remains pending. Focused commands used
  `bash scripts/dev-rust.sh --focused` and acquired
  the shared build slot. A `clippy --lib -- -D warnings` run passed after a
  `collapsible_if` syntax correction. Rustfmt and `git diff --check` passed.
  The current-source development `server` binary built through
  `bash scripts/dev-rust.sh build -p decepticon-quantum-runtime --bin server`.
- A loopback Quantum API with the current binary, in-memory checkpoints and
  a local scripted OpenAI-compatible model answered `/ok` with HTTP 200 and
  listed 21 assistants. The model saw all four artifact mutation tools.
  A thread created a `HYP-01` draft, then committed revision 1 in a second
  `/threads/{id}/runs/wait`; both returned HTTP 200. The checkpoint advanced,
  and its registry was `materialized=true` with one revision. It stored the
  immutable snapshot, current Markdown and registry envelope in `values.files`.
  This was a synthetic StateBackend measurement, with no provider credential
  or target data.
- The same API run exposed a development-mode workspace gap: checkpoint
  `values.workspace_path` was `/workspace/run-a`, but `values.files` keys were
  `/workspace/plan/...` rather than `/workspace/run-a/plan/...`. The server
  selects a raw StateBackend without OpenShell; the graph tests use a scoped
  EngagementBackend. This result does not verify workspace confinement of the
  server's development fallback ([issue #1398](https://github.com/BitterSecurity/Decepticon/issues/1398), subsequently closed by [PR #1400](https://github.com/BitterSecurity/Decepticon/pull/1400)).
  The default Python service and admitted OpenShell path were not exercised.

## Limits

The code does not migrate Python checkpoints, prove atomic filesystem CAS,
enable verifier provenance or permit Rust search finalization. A real Quantum
API run with an OpenShell-admitted workspace is still required before this unit
is represented as operational parity. The create-only primitive removes the generic upload path for admitted OpenShell snapshots, but live workload behavior and the SaaS GCS path remain unresolved ([issue #1396](https://github.com/BitterSecurity/Decepticon/issues/1396));
the shared transfer-response boundary fix ([PR #1395](https://github.com/BitterSecurity/Decepticon/pull/1395))
and development workspace fix ([PR #1400](https://github.com/BitterSecurity/Decepticon/pull/1400))
are merged into this branch. Their focused integration checks passed as
recorded above.
At this measurement, the host had no OpenShell CLI and no listener on the
configured gateway's usual port 8080. The development API can use its
`StateBackend`, but that does not establish OpenShell file persistence.
