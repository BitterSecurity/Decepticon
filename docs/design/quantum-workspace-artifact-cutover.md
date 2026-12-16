# Quantum workspace artifact cutover contract (proposed)

This change adds three inactive building blocks: a diagnostic Quantum source
scan, a deterministic registry-to-view projection with publication/recovery
helpers, and a pinned ready-manifest reader. The production search tools,
engagement backend, specialist return and Python runtime do not call them.
Nothing here authorizes a workspace to enter authority mode. The following
sections define the still-required cutover and the boundaries these blocks
will join when the complete path can be enabled together.

## Authority and activation

The Decepticon PostgreSQL workspace row owns the registry head, pending intent,
ready revision and manifest. A thread checkpoint is a projection. A physical
file is untrusted input until its bytes match the pinned ready manifest. One
workspace changes from legacy to authority mode only after a durable migration
record says that its writers were frozen, all candidates were inventoried and
reconciled, and a bootstrap ready revision was published and verified. Runtime
calls reject a missing or incomplete migration record. No thread or backend
may silently create an empty registry for a workspace with unknown history.

Activation is a single server-side mode for the workspace. Every read and
write surface must consult the same mode; a feature switch on only the
coordinator tool is invalid. An old Python writer cannot observe the Rust PG
freeze flag. Operators must stop or drain that service and prove the absence
of active runs before enabling the migration transaction. A cross-service
cutover that cannot establish this barrier stays blocked. After activation,
an older Python runtime must also be unable to resume against the same
workspace. The supported launch path must select Quantum exclusively and
retire the prior OpenShell binding/sandbox; draft PR #1412 for issue #1394
is a prerequisite for that binding transition. Reusing an old admitted
sandbox or leaving legacy workspace credentials valid blocks activation.
The Quantum Compose override replaces the `langgraph` service, but it does not
revoke a separate old Python process's access to the host workspace bind
mount. The development API also trusts a caller-supplied `workspace_path`.
Neither a blank directory scan nor a PG activation flag proves exclusive
ownership of a new workspace. Admission needs a durable creation claim and a
deployment boundary that prevents legacy processes from opening that path
after the claim. Until both hold, new and existing workspaces stay in legacy
mode.

## Migration inventory

Under a repeatable-read database snapshot, enumerate **all** `lgs_thread`
rows rather than filtering by `data.metadata`: legacy metadata may be absent.
Union their IDs with distinct `checkpoint_blobs.thread_id` values where the
channel is `artifact_registry`, and with pending `checkpoint_writes` on that
channel, including threads whose current values no
longer contain a registry. For each, inspect `data.metadata`, current `vals`
and legacy `doc.values`; read its checkpoint ancestry through the pinned
Quantum saver. An artifact-bearing thread with no trustworthy engagement and
workspace identity is unresolved and blocks migration until explicitly
assigned, even if it is absent from the current CLI thread list. Read each
thread's current valid
checkpoint as a candidate. Walk historical checkpoint ancestry to detect
operations missing from a later projection and forks; ordinary ancestor to
descendant revisions are not conflicts. Read current Python checkpoint
candidates and the physical `plan/artifact-registry.json` as separate sources.
Record source identity, checkpoint ID, registry digest, workspace evidence and
the inventory snapshot in Decepticon PostgreSQL. A candidate whose workspace
cannot be established is unresolved and blocks import. Validate registered
artifact snapshots and identify unregistered protected files rather than
adopting them. Select a descendant only when preserved revision/operation
lineage proves it; otherwise require explicit reconciliation. No candidate is
discarded merely because another has a later timestamp.
The current Quantum scan reports source IDs, binding evidence, checkpoint
heads and active runs only. It does not decode registry blobs, prove lineage,
read Python or filesystem candidates, freeze writers, or authorize activation;
an empty blocker list is only an empty blocker list for that partial scan.

The read-only `discover_quantum_sources` report implements the database ID
union, active-run observation and checkpoint-head diagnostics. An empty
active-run list inside one snapshot is not a durable writer freeze. The report
does not decode checkpoint blobs,
certify a complete ancestry, inspect Python checkpoints or files, freeze
writers, or authorize import. A report without thread blockers is still not
an activation receipt. These missing sources and checks remain mandatory.

Bootstrap the selected registry as a pending revision and generate all managed
view bytes deterministically from it. Publish each view at a revision-specific
path with `put_immutable`, read it back, check its SHA-256 against the PG
manifest, then advance ready. Even an empty registry receives a ready
bootstrap. If a crash leaves pending intent, regenerate the bytes from its
registry and require the exact stored manifest digest before retrying.

## Managed filesystem

Use one `EngagementBackend` resolver for managed paths. For
`read_file`, `ls`, `glob` and `grep`, pin one ready revision at the start of a
logical operation. Enumerate only manifest entries in protected namespaces,
read the revision-specific physical path, and hash the entire file before
returning requested ranges or matches. Missing, altered and unregistered
files fail closed. In particular, physical `plan/artifacts` entries outside
the manifest never appear in a managed listing. Ordinary evidence
paths keep their current backend semantics. Direct agent Bash remains an
untrusted editing surface; its changes cannot update PG ready state.
The present reader primitive verifies only manifest entries under the
requested protected subtree for `ls`, `glob` and `grep`; a listing of the
entire snapshot namespace still scales with its full contents. It is not
attached to the production backend until mixed-directory overlay and
operational capacity are tested.

Create, edit and commit read the current PG head, reject pending intent, build
the next deterministic registry and full view set, and call
`begin_publication`. The publisher verifies immutable files before ready is
advanced. `publish_artifacts` resumes the exact pending revision. Checkpoint
projection updates only after ready. `inspect_artifacts`, task preflight and
specialist handoff capture the same pinned ready snapshot. Specialist return
uses its captured revision and assigned UUIDs to validate changed draft bytes,
then commits through the same authority. OPPLAN baseline restoration must not
republish artifact files from a checkpoint.
The specialist-return protected-state boundary belongs to issue #1432 and
must remain in force while its document import is moved to PG authority.

The actual operational plan file is `plan/opplan.json`; there is no runtime
`plan/OPPLAN.md` artifact view. OPPLAN's objective/fact state is currently
thread-scoped, while that file is shared by workspace and uses a separate
revision check. It is **not** part of the artifact view manifest. Generic
managed `read_file`/`ls`/`glob`/`grep` must not silently treat it as an artifact
view. A dedicated OPPLAN read/write adapter must define whether `/new` adopts
the existing workspace plan or starts a separate thread plan, then pin and
verify that plan on its own terms. Until that ownership contract is resolved,
an artifact-only cutover cannot claim all of `plan/` is protected.

The foundation's 128-view and 5-MiB total limits are removed before cutover.
A manifest may describe many immutable objects. Each individual transfer
retains a 5-MiB limit below the OpenShell bridge limit; workloads with larger
single views need chunking or a measured product limit before activation.
Reads verify the complete bytes before returning partial content.

## Required behavioral evidence

- `/new` creates two Quantum threads on one workspace; each sees the same
  ready documents and sequential UUID/number allocation.
- Two server instances race a mutation; exactly one head CAS wins. Replays
  return pending or already-ready status, never an old registry as current.
- A crash before and after every immutable write or ready update recovers from
  pending intent without losing a revision or publishing a stale head.
- A different workspace or installation cannot read or mutate the registry.
- Altered, missing, symlinked and unregistered protected files are rejected
  by `read_file`, `ls`, `glob`, `grep`, inspect and specialist return.
- Writer tasks cannot promote an unassigned or stale document; verifier and
  reporter provenance survives `/new` and restart.
- Python and Quantum legacy candidates that diverge block migration; a
  proven ancestor/descendant chain migrates without inventing revisions.
- A real PostgreSQL service and an admitted OpenShell backend exercise the
  enabled path. Local disk pressure or an unavailable live sandbox is reported
  as a limit, not an inferred pass.
