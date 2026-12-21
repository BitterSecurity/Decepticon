# Exact-binding daemon Unit 5 checklist

- [x] Fetch and confirm fresh `origin/main@99470ec5`.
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
  1/1, registry key 1/1, registry convergence/retry/exact eviction 2/2 and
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
- [x] Pass native Windows store/service gates. Rust 1.100.1 MSVC passed Work
  service 20/20, reconciliation 7/7 with three declared live ignores, runtime
  registry 2/2 and guarded transport 10/10. All-target Windows Clippy first
  exposed the existing Unix-only `Git::at` helper on Windows; narrowing its
  `cfg` to its actual test platform fixed the root cause and the rerun passed
  with warnings denied.
- [x] Pass full package, all-target Clippy, formatting and diff checks. Exact
  final Linux passed 646 tests with 24 declared environment-gated ignores,
  all-target Clippy with warnings denied, rustfmt and `git diff --check`.
- [ ] Pass independent exact-head correctness and no-comments review.
- [ ] Publish through official Entire and a ready PR.
- [ ] Merge under expected head, generate the separate mechanical history PR,
  confirm remote-main trees and clean only integrated worktrees.
