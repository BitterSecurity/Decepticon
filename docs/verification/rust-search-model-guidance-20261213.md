# Rust search model guidance, 2026-12-13

## Scope

The Rust Quantum coordinator appends a bounded search guidance block to model
requests when a valid protected search session is present and policy version
is absent or 2. The existing middleware also exposes `inspect_artifacts` only
under that eligibility rule. The guidance describes the read-only capability
actually installed in Rust and distinguishes conversational turns from active
search turns. It does not claim that document writing, search review or terminal
receipt enforcement have been ported.

The model-visible block uses only the typed session status enum, a boolean turn
flag and an integer plan revision. It omits thread/run IDs, the free-form
reason, timestamps, task IDs and the raw checkpoint JSON. The existing
workflow contract and initial system prompt remain in the model request.

## Design and accepted deviation

The Python middleware appends its full artifact/search policy and raw
`search_state`. That text references tools absent from the Rust coordinator
and can promote a caller-provided run ID into system instructions. The Rust
block reports only installed capability and bounded status. The first sketch
also proposed a receipt-present flag. It was removed because a nonempty
checkpoint value is not yet a validated terminal receipt in Rust. The
coordinator's existing `SearchCheckpointMiddleware` owns model guidance; no
extra graph hook node or new checkpoint field was added.

## Local evidence

- Base `76849b10`: test-first actual coordinator graph request captured no
  `<artifact-search-v2>` block (1 expected failure, 454 filtered). The RED
  test covered default coordinator, explicit policy v2 with a forged
  `<system>` run ID, unsupported policy, a non-search workflow and a
  specialist. Compiled through `bash scripts/dev-rust.sh --focused test ...`
  using the Git-common target and shared build slot.
- The first RED attempt was deferred before Cargo with exit 75 because a
  temporary local coordinator policy required 6 GiB while C: had about
  5.2 GiB free. The owner restored the user-approved 5 GiB floor. The
  exact RED then ran with C: above 5 GiB. No alternate target was made.
- First GREEN focused graph test: 1 passed, 0 failed, 454 filtered in 0.65s
  after a 2m01s compilation. It verified eligibility, tool visibility,
  retained workflow/system text and omission of the forged run ID. A small
  readability and receipt-claim correction followed; final gate results
  appear below.
- The queued full Rust library gate returned exit 75 before Cargo when the
  shared build slot opened after an unrelated Windows build: C: had 3.8 GiB
  free, below the user-approved 5 GiB floor; WSL had 773.1 GiB free. No
  rerun or Clippy job was admitted under that floor then. On 2026-12-16,
  after C: recovered to 9.4 GiB, a new worktree based on current main
  cherry-picked only the source and verification work, preserving the older
  worktree and omitting its hand-edited changelog under policy #1357.
- Current-source focused Cargo check passed. The focused graph test passed:
  1 passed, 460 filtered out. Full Rust library tests passed: 446 passed,
  15 ignored, 0 failed. The ignored tests include live dependencies and were
  not exercised.
- Clippy on all runtime targets with `-D warnings` initially found a
  test-only nested type complexity; a named capture alias fixed it. The
  final Clippy rerun passed. Rustfmt and `git diff --check` passed.

## Limits

This verifies model request composition in a local Quantum graph with a
test model. It does not establish real provider behavior, completion
enforcement, artifact mutation/publication, checkpoint migration or
CLI/TUI/OpenShell parity. Those remain in #1309 and #1254. The default
service is still Python and no OSS release has been made.
