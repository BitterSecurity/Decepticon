# Unit 8 draft PR disposition

Status: provisional until the Unit 8 feature PR is merged and its reviewed tree is present on
remote `main`. Do not close these drafts from design evidence alone.

## PR #1422

Intent: persist observations for one claimed Quantum run and prevent duplicate invocation.

Disposition after Unit 8 merge: close as superseded if the merged Unit 8 tree retains every
mapping below.

| Draft behavior | Unit 8 replacement |
|---|---|
| `work_run_invocations` one-time marker | schema v10 `quantum_observation_commits` plus typed dispatch and observation authorities |
| caller-supplied `Graph`, `RunOpts`, `RunControl` | process-owned `QuantumInvoker`; clients receive no raw graph or run-control capability |
| 64-entry writer and Values/Tools stream | bounded 128-entry FIFO with an explicit safe projection allowlist |
| best-effort async `Drop` attention update | durable observation or cancellation commit before the runtime signal |
| writer abort and generic attention state | exact terminal, cancellation and `OutcomeUnknown` state transitions |
| invocation success after graph and writer success | quiescent official saver plus exact manifest attestation before terminal seal |

Reasons not to merge the draft directly:

- Its own verification says compilation, native execution, ordering under load, SQLite contention
  and Windows packaging were not run.
- It mutates `CHAGELOG.md` in the feature branch, contrary to the established post-merge generated
  history flow.
- Invocation authority is not tied to a fresh `WorkRuntimeRegistry` authorization at claim and
  dispatch boundaries.
- Cancellation is signalled before a durable cancellation decision and cleanup is best effort.
- The graph and run controls cross the public boundary, leaving duplicate authority outside the
  process owner.

## PR #1427

Intent: assemble a coordinator and specialist Quantum graph from work-bound tools.

Disposition after Unit 8 merge: close as partially superseded, then preserve any still-needed
tool-manifest work as a new current-main unit. Unit 8 replaces invocation ownership, not every tool
adapter in this stacked draft.

| Draft behavior | Current or Unit 8 replacement |
|---|---|
| shared `execution_graph` construction | already present on current `main` and used by the current Quantum runtime |
| public graph construction returning `Graph` | process-owned graph resolution inside `QuantumInvoker` from the second fresh runtime binding |
| admitted backend selected before invocation | `WorkRuntimeRegistry::attach` immediately before dispatch; no stale first binding captured |
| observation policy passed into graph construction | Unit 8 owns a fixed projection boundary and durable observation authority |

Reasons not to merge the draft directly:

- It is a stacked branch with direct changelog conflicts and a much older pre-Unit-1 ownership
  model.
- Its verification explicitly stopped before compilation and contains no native OpenShell or
  real-model proof.
- It exposes raw graph construction and does not own dispatch, saver quiescence, terminal sealing
  or restart classification.
- Public web, Neo4j, opscontrol and notification gaps named by the draft must be re-audited after
  Unit 8 instead of being silently declared covered.

## PR #1429

Intent: own setup and invocation for one claimed desktop run.

Disposition after Unit 8 merge: close as superseded if the merged feature proves the runtime and
terminal mappings below. Desktop Start remains a later client-route unit.

| Draft behavior | Unit 8 replacement |
|---|---|
| caller-visible `WorkRunOwner::execute` | process-owned `QuantumInvoker::invoke` and detached owner |
| one `WorkBinding::attach` before graph construction | two fresh `WorkRuntimeRegistry::attach` checks, including one immediately before dispatch |
| string errors and generic attention state | typed rejection, cancel, terminal and `OutcomeUnknown` results |
| best-effort `ClaimGuard::drop` | durable recovery rows and exact restart classification |
| close the transport on every exit | runtime-registry lifecycle owns the exact reusable binding |
| graph success commits completion | graph stop, queue drain, saver quiescence and exact manifest attestation gate terminal closure |

Reasons not to merge the draft directly:

- Its own verification stopped before compilation and reports no native or real OpenShell/model
  run.
- It captures one binding before graph construction and has no authorization refresh at dispatch.
- Its drop path spawns an unawaited state change, so a crash can lose the only recovery decision.
- It converts typed boundary failures to strings and cannot distinguish a safe rejection from an
  ambiguous post-dispatch outcome.
- It conflates runtime ownership with desktop Start. Unit 8 must land the internal owner first;
  the desktop route is qualified separately on current `main`.

## Closure gate

Close a draft only after all of the following are true:

1. The Unit 8 feature PR is merged under its reviewed head and the resulting tree is on fresh
   remote `main`.
2. Focused and full Linux plus native Windows invocation, migration, cancellation, restart and
   real-graph gates pass.
3. Independent correctness and no-comments reviews pass.
4. Each closure comment links the replacement PR and states which draft-only scope remains for a
   later current-main unit.
