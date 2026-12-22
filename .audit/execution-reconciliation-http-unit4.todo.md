# Execution reconciliation HTTP Unit 4

Exit condition: an authenticated current-main Work service can start or resume
exactly one durable OpenShell reconciliation attempt for the current immutable
execution intent, report its side-effect-free status, survive retryable and
unknown external outcomes without rotating identity, pass focused/full/native
and retained-gateway verification, pass independent exact-head review, and land
through a ready PR plus the separate mechanical changelog PR.

## Session pickup

- [x] Read the durable goal, design, backup sub-scope, repository instructions,
  prior Unit 2/3 designs, and the append-only execution trail.
- [x] Reconstruct the branch, latest `origin/main`, merged work, retained live
  gateway, open PR stack, and exact Unit 3 resume point.
- [x] Diff completed work from pending work. Unit 3 is merged and must not be
  repeated; Unit 4 starts at product orchestration of its admitted binding.
- [x] Verify inherited Unit 3 claims against Git history, current source, PR
  merge commits, and retained evidence rather than rerunning completed work.
- [x] Route the remaining work to the Feature and Autonomous run playbooks.

## Feature

- [x] Trace the affected subsystem.
- [x] `architect` for the shape. Two shapes were traced; authenticated
  one-step reconciliation is the first closed product boundary. Independent
  architecture review selected the same shape.
- [x] Write the throughput checkpoint as four todo items.
- [x] Delegate code-writing to a subagent using the configured feature model
  with a specific scope and success criteria.
- [x] Verify on the matching surface. Inconclusive or wrong-surface is not a
  pass.
- [x] Rebase into small, ordered commits. Stack follow-ups.
- [ ] If the design is contested, `interrogate` before shipping.
- [ ] Run Opening a PR.

## Throughput checkpoint

- [x] **Blocking first steps.** Commit the accepted domain/transport sketch and
  the failing public HTTP behavior before production implementation.
- [x] **Independent workstreams.** n/a: the route, service configuration, local
  transport, binary startup and behavior tests share one Rust type contract.
  Splitting them would leave an uncompilable or falsely configured product.
- [x] **Shared mutable state.** Give the implementation owner a dedicated
  writer worktree. Serialize integration and live gateway mutation; do not let
  two actors write one branch, database or gateway namespace.
- [x] **Smallest safe decomposition.** HTTP orchestration is one unit. Exact
  binding daemon attachment follows after this unit can produce the binding;
  run events and Quantum dispatch remain later units.

## Autonomous run

- [x] State the exit condition as a checkable predicate before the first
  iteration.
- [x] Pick the wake mechanism. No external event exists before the PR; use task
  completion notifications and direct local command completion. PR checks use
  the repository watcher after opening.
- [x] Each iteration makes the smallest evidence-backed change, verifies it,
  commits an advance, and discards changes that do not help.
- [ ] Address related defects through separate units and return to the exit
  predicate.
- [ ] Checkpoint every iteration in the external execution status and TSV
  trail.
- [ ] Stop only when the predicate is met or record a genuine blocker without
  weakening it.

## Review corrections

- [x] Return the durable reason-bearing admission view for initial and replayed
  needs-attention POSTs.
- [x] Prove concurrent POSTs share the exact attempt UUID, resource names,
  response and immutable binding.
- [x] Preserve typed OpenShell transport and authentication failures through
  reconciliation instead of matching rendered error strings.
- [x] Keep the concrete OpenShell runner factory at the sandbox boundary.
- [x] Remove the dead image-only router wrapper, anchor the audit to the base
  state, and prove non-UTF-8 endpoint rejection on Unix.
- [x] Rerun focused tests, the full Linux package, all-target Clippy, formatting
  and diff checks after the corrections.
- [x] Pass native Windows Work service and reconciliation tests and rerun the
  retained-gateway HTTP flow with final owned inventory zero.

## Rust migration evidence

- [x] Confirm `rust-anything 6.3.0` and run the obligation check. The repository
  wide detector still reports unrelated Python benchmark/application
  obligations, so this unit cannot claim the whole-app lift or zero blockers.
- [x] Record current-main behavior before changing the public Work route.
- [x] Keep the unit Rust-native and add no Python or legacy runtime fallback.
- [ ] Update the product port map/handoff evidence after the unit lands.
