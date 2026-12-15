# Quantum development state backend scope, 2026-12-16

## Affected path

When the Quantum server has no `DECEPTICON_OPENSHELL_ENDPOINT`, it uses a
checkpoint-backed `StateBackend`. Before this change, the server passed that
backend to graphs without the engagement path adapter. A synthetic loopback
Quantum API run on the separate #1309 artifact branch, with
`workspace_path=/workspace/run-a`, created and committed an artifact, but its
checkpoint `values.files` used `/workspace/plan/...` keys.
The registered artifact was marked materialized even though its files were
outside the run's workspace path. The run used a local model mock and did not
exercise OpenShell.

## Local regression

- Test-only commit `897ccd71`: focused server test failed as expected with
  `0 passed, 1 failed`. The missing key was
  `/workspace/run-a/plan/note.txt` after a write through the development
  backend.
- Test-only commit `eaaabb73`: a legacy file created by the raw StateBackend
  remained readable through a nested run. The focused test failed as expected
  with `0 passed, 1 failed` at `read.content.is_none()`.
- Test-only commit `b7bdd23a` added a virtual listing assertion and a
  missing-workspace rejection assertion.
- Initial fix commit `88bd7e5f` routes the development fallback through
  `EngagementBackend(StateBackend)`. A further source review found that two
  accepted workspace identities, `/workspace/a` and `/workspace/a/b`, share
  the same physical key prefix under that direct mapping. Test-only commit
  `95c4817d` covers parent and shared-root overlap. The nested red command
  returned 75 when Windows C: fell below the build gate after another build;
  it did not run on the pre-namespace code.
- Fix commit `e20799cd` uses a distinct opaque file-key namespace derived
  from each validated workspace identity. The focused server suite passed
  **5 tests, 0 failed**. It covered sibling, parent-child and shared-root
  separation, a legacy unscoped key, and an absent workspace identity.
  The namespace unit test passed **1 test, 0 failed**. Server Clippy with
  `-D warnings` and the debug server build both exited 0 through the shared
  build slot.

The affected commands use `bash scripts/dev-rust.sh --focused test -p
decepticon-quantum-runtime --bin server <test-name>`. A first attempt returned
75 because Windows C: was below the shared build coordinator's 5 GiB minimum.
No Cargo command bypassed the coordinator.

## Quantum API replay

The built `server` ran in memory on `127.0.0.1:18139` with a disposable
OpenAI-compatible model mock on `127.0.0.1:18130`. A local nonempty key file
was used and its contents were not printed. No OpenShell endpoint was set.
`GET /ok` returned HTTP 200. The mock emitted one `write_file` call with
`file_path=/workspace/plan/note.txt` for each run:

- A thread with `workspace_path=/workspace/a` completed. `GET /threads/{id}/state`
  showed `/workspace/.decepticon-dev-state/a6040713.../plan/note.txt`.
- A second thread with `workspace_path=/workspace/a/b` completed with the
  same virtual file path. Its state used a distinct
  `/workspace/.decepticon-dev-state/21236624.../plan/note.txt` key.
- A thread with no `workspace_path` received `No engagement workspace is set`
  from `write_file`; its state had no file keys.

The server and mock were stopped after the requests. The disposable planning
directory and API response files were removed. The mock script and key file
belong to the separate #1309 task and were preserved.

## Compatibility and limits

No existing checkpoint file keys are moved or deleted. A run with a nested
workspace cannot read a legacy unscoped file through the scoped backend;
operators must verify ownership before moving any needed development data.
The caller-supplied development `workspace_path` is not an authentication
mechanism. A caller who can claim another workspace identity can still select
that work's namespace; this change prevents accidental key overlap, not
unauthorized API access.
The admitted OpenShell backend and default Python service are unchanged.
The development API trusts its caller's claimed `workspace_path`; this file
namespace is not authorization. The two API threads used an in-memory state
store. This measurement does not establish production OpenShell behavior,
cross-process persistence or Python checkpoint migration. The earlier
pre-namespace nested regression was not executed because of the disk gate;
the source path and final green test cover its expected behavior.
