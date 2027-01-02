# Published v2.2.2 forward upgrade qualification

The installed qualification workflow builds the current source candidate and
runs six disposable v2.2.2 installations with the published installer,
launcher, configuration and images. Each installation uses a separate Compose
project, home, ports and a local model stub. The harness reports only bounded
checks and image IDs. No target or user installation is used.

The first installation sends a synthetic chat through the v2 API, stops the
stack, copies the source data through the launcher migration decision and
verifies the imported messages, checkpoint, session listing and source file
hashes. It then sends a candidate chat, restarts the same candidate stack and
verifies both conversations, workspace files and operator settings.

The second installation declines import. It verifies that the old thread is
absent from authenticated direct and filtered API reads, that no candidate
rows were created for it, and that a new candidate chat survives restart.
The v2 source remains byte-identical and readable by the migration helper.

The third installation writes one exact synthetic legacy RoE whose only target
is TEST-NET-1 address `192.0.2.10`. Unattended `serve` must refuse the scope,
create no trusted copy, start no candidate API container and preserve the v2
source files. The harness checks the RoE bytes against its fixed fixture and
confirms the installation is under `/tmp/decepticon-rollback-*` before answering
the launcher's interactive approval prompt. The launcher displays the SHA-256
of those reviewed bytes and rechecks it before writing host-owned trusted
state. The harness verifies the trusted bytes, candidate startup, authenticated
API response, conversation readback and same-volume candidate restart. A
changed or relocated RoE fails before approval.

The fourth installation completes the explicit checkpoint migration, then
simulates an upgrade interrupted before the candidate API starts. It stops the
candidate project's services, checks the original v2 source hashes, and uses
the pre-upgrade archive to restore a separate v2.2.2 root and Compose project.
The archive helper verifies its checksums before restore. The harness checks
the restored source hashes, launcher binary, workspace files and operator
settings, then starts the **published v2.2.2 launcher** and reads the exact
original thread, checkpoint, messages and TUI metadata through its API. It
stops and restarts that v2 stack and repeats the readback. This qualifies only
the post-migration, pre-candidate-start interruption boundary; it does not
inject a process kill during the migrator's database transaction.

The fifth installation introduces a target database without a migration
receipt in its disposable candidate project. `decepticon migrate` must refuse
that existing target. The harness then verifies the unchanged original v2
source and performs the same isolated snapshot restore and published v2.2.2
launcher/API readback. This tests the existing-target fail-closed path, not a
partial target write or a mid-transaction interruption.

The sixth installation intentionally fails the second volume creation during
one isolated v2 snapshot restore. The restore must leave its staged home
unpublished and only one partial test volume. The harness then verifies that
the original v2 source is unchanged, restores the same checked archive into a
new disposable project, and starts/restarts the published v2.2.2 launcher to
read the original conversation and session metadata through its API. This
tests interrupted restore recovery without deleting the partial volume until
the failed project's guarded cleanup.

Run locally with the candidate images tagged for the chosen source and a
source-built launcher:

```sh
python3 -m unittest discover -s tests -p test_upgrade_readback.py
python3 scripts/qualification/v222_upgrade_rollback.py \
  --launcher /absolute/path/to/source-built/decepticon \
  --tag 3.0.0-dev --workspace legacy \
  --report-dir /tmp/decepticon-upgrade-report
```

The script requires Linux, Docker Compose, published v2.2.2 access, the local
candidate images listed in `REQUIRED_CANDIDATE_IMAGES`, and a host address
reachable from the disposable containers. The workflow builds the five
candidate images and launcher from its exact checkout. A local run should use
an isolated Docker host because the OpenShell gateway occupies fixed ports.
The harness refuses a project collision and verifies cleanup of its project
resources. The private disposable home and command logs remain under `/tmp`
for inspection; CI uploads only `report.json`.

A passing source run does **not** qualify v3-to-v2 conversion of new candidate
state; that reverse conversion is outside this release's support contract.
Candidate release artifacts require separate evidence under `RELEASE.md`
and issue #1254. A kill during migration writes remains untested by this
controlled recovery drill. Persisted Work graph pin compatibility is a
pre-release source-install issue under #2044, outside the public OSS v3 gate;
Work was not included in the published v2.2.2 OSS installation.
