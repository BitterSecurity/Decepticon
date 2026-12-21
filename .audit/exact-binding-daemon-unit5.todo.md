# Exact-binding daemon Unit 5 checklist

- [x] Fetch and confirm fresh `origin/main@e2ec083a` after the final rebase.
- [x] Search Entire history before source inspection; record that the key old
  commits have no checkpoint transcript.
- [x] Trace the current WorkStore, reconciliation, daemon, admission, transport
  and Work service boundaries.
- [x] Reject an unattached helper and mutation inside the binding-admission
  idempotency boundary.
- [x] Incorporate the first independent architecture rejection: cached
  readiness, authority linearization, interval math and typed errors.
- [x] Incorporate the second independent architecture rejection: effective
  authorization components across blackouts, dispatch-boundary errors and
  bounded storage failures.
- [x] Pass the third independent architecture review of the corrected sketch.
- [x] Recover the Windows shared-build floor without deleting current verified
  Unit 4 hashes or shared dependency caches.
- [x] Re-run the pre-change daemon, transport and WorkStore authorization
  baselines: 1, 9 and 5 focused tests passed.
- [x] Commit the accepted architecture before production code (`67ee6528`).
- [x] Record the first failing public HTTP and WorkStore contract tests:
  `bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime
  effective_authorization_components_preserve_blackout_boundaries -- --exact`
  failed before production edits with four `E0425` errors because the effective
  authorization component function did not exist. The same RED commit adds
  runtime-route assertions; the route is absent at this point.
- [x] Record failing registry and command-guard tests. After preserving the
  uncommitted GREEN work, `bash scripts/dev-rust.sh --focused test -p
  decepticon-quantum-runtime --test work_runtime_registry` fails on the RED
  base because `sandbox::work_runtime` does not exist. The transport unit test
  likewise requires the missing typed attach error, guarded exec result and
  precedence function.
- [x] Implement bound authorization, exact Ready-only runtime verification,
  registry, guarded daemon/transport and authenticated runtime routes.
- [x] Pass focused Linux behavior and lint gates. Current focused evidence:
  effective component 1/1, guarded precedence 1/1, Ready-to-Completed rejection
  1/1, registry convergence/retry/exact eviction 2/2 and
  unconfigured runtime route 1/1. The first Work service run found three
  binary configuration-order regressions (23/26); after restoring early
  environment/client validation, those exact three tests pass 3/3. Full
  service rerun passed 26/26; the package gate passed 646 tests with 23
  environment-gated tests ignored. All-target Clippy with warnings denied,
  rustfmt check and `git diff --check` pass. The final registry-only rerun
  passed 2/2 after the test-lint cleanup. Final self-review added a second
  authority check after raw-client acquisition and exact-cell eviction on an
  expired/changed initial snapshot; lib Clippy, registry 2/2 and guarded-exec
  precedence 1/1 pass after those changes.
- [x] Pass retained-gateway restart/reattach verification with zero owned
  inventory. RED compile evidence: the ignored retained-gateway HTTP test
  admits, attaches, executes a guarded request, restarts with endpoint-only
  configuration, reattaches and cleans exact resources, but `--no-run` fails
  with two `E0599` errors because `WorkRuntimeBinding` has no read-only managed
  identity accessor to prove PID/start reuse without exposing it over HTTP.
  The GREEN adds only a borrowed read-only registry-binding accessor for this
  process identity; the HTTP response remains limited to Work, intent, binding
  digest and state. The integration target now compiles, its non-live tests
  pass 7/7 with three retained-gateway tests ignored, targeted Clippy passes
  with warnings denied, and formatting/diff checks pass. OpenShell 0.1.12 then
  attached one binding, executed through the guarded daemon, restarted the
  Work service and registry with endpoint-only configuration, reattached PID
  `94` with start identity `13091901`, executed again and removed the exact
  workspace and sandbox. The live test passed 1/1 in 18.96 seconds and final
  owned inventory was zero.
- [x] Re-run native Windows store/service gates on the corrected exact head.
  The first Rust 1.100.1 MSVC run passed 19/20 Work service tests and reported
  one `NotFound` while opening a fresh temporary WorkStore. The exact test then
  passed 1/1, five fresh 20-test parallel processes passed 100/100, and the
  complete gate passed Work service 20/20, reconciliation 7/7 with three
  declared live ignores, runtime registry 2/2, guarded transport 11/11 and
  all-target Clippy with warnings denied. No code change was made for a failure
  that could not be reproduced across 121 subsequent same-surface cases.
- [x] Re-run full package, all-target Clippy, formatting and diff checks on the
  corrected exact head. The package passed 650 tests with 25 declared
  environment-gated ignores. All-target Clippy with warnings denied, rustfmt
  and `git diff --check` passed on the same source tree.
- [x] Correct the first exact-head review blockers. Detailed snapshots now
  reject name, ID, workspace, required-label and image drift on both sides of
  the policy read; a final inventory re-observes exact workspace ID, labels
  and image. The production guarded-dispatch sequence has injected zero-call
  and post-dispatch precedence tests, and every typed runtime error has a
  bounded HTTP mapping test. The redundant derived-key test was removed and
  `WorkAdmissionSource` is private. The corrected library run passed 504/504
  with 16 declared live ignores.
- [x] Pass a real `work_server` process restart. Two separately spawned
  processes reauthenticated to OpenShell, reopened the WorkStore, acquired the
  server lease and returned the same runtime receipt. The first process
  received endpoint and image configuration. The second explicitly removed
  the image environment value and received only the endpoint. The corrected
  live test passed 1/1 in 10.13 seconds and final exact-owned inventory was
  zero. Its non-live target passed 7/7 with four declared live ignores, and
  focused Clippy passed with warnings denied.
  The separate registry replacement test again passed 1/1 in 12.70 seconds,
  reused managed PID `94` and start identity `13528780`, and left final
  exact-owned inventory zero.
- [x] Pass independent exact-head correctness and no-comments review. Both
  reviewers returned PASS for `87822405` against `main@e2ec083a`. Correctness
  rechecked the complete gateway observation, production guarded sequence,
  HTTP mapping and endpoint-only second process. No-comments found no stale
  claim, unnecessary wrapper, public API, suppression or duplicate test.
- [ ] Publish through official Entire and a ready PR.
- [ ] Merge under expected head, generate the separate mechanical history PR,
  confirm remote-main trees and clean only integrated worktrees.
