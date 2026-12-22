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
| caller-supplied `Graph`, `RunOpts`, `RunControl` | process-owned `QuantumInvoker`. Clients receive no raw graph or run-control capability |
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

## PR #1423

Intent: reopen one Work's durable run and bounded event pages in the desktop.

Disposition after Unit 8 merge: close as partially superseded. Unit 8 replaces the store query and
shared Work route. Preserve the Manul-based desktop projection, polling and finding presentation as
a new current-main client unit after the runtime contract merges.

The draft cannot merge directly because it is stacked on the obsolete event bridge, did not compile
the Rust path and did not render a stored native run. Its browser preview proved only the empty
`Not started` state.

## PR #1424

Intent: commit one claimed run's terminal result only after its event writer drains.

Disposition after Unit 8 merge: close as superseded. Unit 8 replaces the marker and generic
attention state with typed terminal authority, a final `GraphStopped` observation, quiescent saver
attestation and an acknowledgement-loss resolver. Completed, Paused, Failed, Cancelled and
OutcomeUnknown remain distinct durable states.

The draft never compiled or ran SQLite and had no official saver seal, graph pin or recovery from
an uncertain terminal commit.

## PR #1425

Intent: omit the legacy workspace event writers for a native Work graph while keeping runtime
events.

Disposition after Unit 8 merge: close as superseded if the final tree keeps the typed observation
policy. The API server explicitly uses `LegacyWorkspaceFile`. The Work catalog uses
`RuntimeEventsOnly` for the coordinator and every specialist, including summarization, so Unit 8's
redacted durable event ledger is the Work route's only event authority.

The draft is useful design input but did not compile and had no durable event ledger or production
Work invocation.

## PR #1426

Intent: bind file, bash, browser and verification tools to one admitted Work sandbox.

Disposition after Unit 8 merge: close as superseded if the final binding-scoped graph and live
OpenShell gate pass. Unit 8 rebuilds the adapters around the current `WorkRuntimeBinding`, accepts
only the sandbox-private `/workspace` root and resolves the graph only from the second live attach.

The draft's `WorkBinding` and claim generation predate the merged execution-intent, exact-binding,
Quantum-run and saver authority. Its tests never compiled and no real OpenShell or Windows path ran.

## PR #1427

Intent: assemble a coordinator and specialist Quantum graph from work-bound tools.

Disposition after Unit 8 merge: close as partially superseded, then preserve any still-needed
tool-manifest work as a new current-main unit. Unit 8 replaces invocation ownership, not every tool
adapter in this stacked draft.

| Draft behavior | Current or Unit 8 replacement |
|---|---|
| shared `execution_graph` construction | already present on current `main` and used by the current Quantum runtime |
| public graph construction returning `Graph` | process-owned graph resolution inside `QuantumInvoker` from the second fresh runtime binding |
| admitted backend selected before invocation | `WorkRuntimeRegistry::attach` immediately before dispatch. No stale first binding is captured |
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

## PR #1428

Intent: build the first graph input from the exact approved chat and RoE context.

Disposition after Unit 8 merge: close as superseded if the final route derives Start and Retry
input from current `BoundSandboxAuthorization`. The replacement must verify the exact intent and
completed approval turn before and after reading the bounded intake context, append the fixed
approved-engagement instruction and force `workspace_path` to `/workspace`. The client cannot
supply graph input.

The draft used obsolete claim and generation types, never compiled and had no current run pin,
second attach or durable invocation request digest.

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
- It conflates runtime ownership with desktop Start. Unit 8 must land the internal owner first.
  The desktop route is qualified separately on current `main`.

## PR #1430

Intent: expose Start for an approved chat Work and render preparation plus durable progress in the
desktop.

Disposition after Unit 8 merge: close as partially superseded. Unit 8 replaces the backend Start,
Retry, Resume and observation contract. Preserve the explicit desktop approval action, pending
request recovery and Manul-based progress presentation as a new current-main client unit that uses
the merged route.

The draft is stacked on the obsolete owner. Its Rust path never compiled and no native model,
OpenShell, sandbox, Tauri or installer flow ran. The retained screenshot contains no Start button
and cannot qualify the product behavior.

## Closure gate

Close a draft only after all of the following are true:

1. The Unit 8 feature PR is merged under its reviewed head and the resulting tree is on fresh
   remote `main`.
2. Focused and full Linux plus native Windows invocation, migration, cancellation, restart and
   real-graph gates pass.
3. Independent correctness and no-comments reviews pass.
4. Each closure comment links the replacement PR and states which draft-only scope remains for a
   later current-main unit.
