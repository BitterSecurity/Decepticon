# v2.2.2 to Rust agent server: installed upgrade and candidate restart

`scripts/qualification/v222_upgrade_rollback.py` installs the published v2.2.2
release, creates data through the running product, upgrades it to a candidate
build and restarts the candidate. CI runs only this forward path. It checks
the Docker start time, imported messages, new checkpoint and messages,
workspace files, settings and v2 source hashes. A failed startup still fails
qualification. This does not establish reverse compatibility, restoration
after a failed upgrade or interrupted graph resumption.

The conversation fixture follows the TUI write sequence. It creates the v2
thread and then patches its metadata. The candidate sends metadata on creation.
After each chat, after import and after restart, direct lookup and the filtered
thread list must agree on the assistant, workspace, engagement, title and last
use time for each expected session. This checks API responses only.

CI also uses a separate unscoped v2 installation with `--start-fresh`.
The first migration answer must decline the import. Both thread lookup and
state lookup must return authenticated 404s, with zero rows for the original
thread in all four PostgreSQL tables. The filtered session list must be empty
before creating a new chat and contain only that chat after restarting v3.
The seven source hashes must match and the read-only helper must still decode the
original store. This does not test a user-facing export. The third fixture
keeps the legacy scope unapproved. It requires exit 1 and the launcher's
specific refusal, no trusted scope before or after, no running API container
for this Compose project and unchanged source hashes. A crash, an unknown
error or unattended success fails the test. Startup after operator review
and its API check remain blocked. The workflow stays unsuccessful until
those checks have independent evidence.

The rollback measurements below belong to the historical `--round-trip`
scenario. CI no longer runs that scenario. Its failures remain recorded.

No provider was called and no engagement ran against a target: a stub inside the
script answers every model request, and the scope names only TEST-NET address
`192.0.2.10`. No existing installation or user data was used.

## What was measured

| Item | Value |
| --- | --- |
| Old release | v2.2.2 installer, launcher and published images |
| Candidate | built from main `2b567789`: launcher, Quantum agent, LiteLLM, Skillogy |
| Sandbox | published 2.2.2 image retagged as the candidate (not built from main) |
| Upgrade step | launcher, `docker-compose.yml`, `config/litellm.yaml` and `.version` replaced, as `decepticon update` does |
| Host | Linux x86_64 cloud container, Docker 29.10.2 |

`decepticon update` itself cannot be run: there is no published v3 release for it
to download.

## Results

| Check | One chat run | State write, no run | Chat run, then v2.2.2 restarted |
| --- | --- | --- | --- |
| `decepticon migrate` keeps the conversation | fail | pass | fail |
| Candidate `serve` starts on the installed home | fail | fail | fail |
| Starts once `decepticon-public-web:local` is supplied by hand | pass | pass | pass |
| Launcher commands, `status`, `.env`, workspace and `plan/roe.json` | pass | pass | pass |
| New thread and chat run through port 2024, with token | pass | pass | pass |
| Client without a token (as v2.2.2 allowed) | 401 | 401 | 401 |
| Rollback: earlier conversations identical, both methods | pass | pass | pass |
| Rollback: work started on the candidate still there | fail | fail | fail |

Totals are 26 passed and 6 failed for one chat run, 27 and 4 for the state write, and
27 and 6 for the restarted case.

## What fails

### 1. `migrate` refuses data written by an ordinary chat run

| Case | First refusal |
| --- | --- |
| One chat run | `.langgraph_retry_counter.pckl: unhashable pickle dict key` |
| Chat run, then restart | `.langgraph_checkpoint.2.pckl: unsupported pickle reduce __builtin__.bytes` |

The retry counter holds one `{UUID: 1}` entry after a run. The migrator binaries
built from the heads of #2090 (`9f655832`), #2099 (`f0a4dabf`), #2105
(`e6d8b653`) and #2107 (`5797372b`) give the same two refusals on the same data.

There is at least one more behind these. On a copy of the data with the retry
counter emptied, and a scratch patch that accepts the empty `bytes` value (not
part of this change), main refuses with `ops runs is not an empty list`.

The one passing case writes thread state through the API without running the
agent, which is how the earlier fixtures were made.

### Retry counter provenance and recovery meaning

The published v2.2.2 `uv.lock` pins `langgraph-runtime-inmem==0.30.0`
(wheel SHA-256 `08a36b83b5e32fe6e30cb25062a1e671a42e2a0206e4043cc95f41198dcbbb12`)
and `langgraph-api==0.10.0` (wheel SHA-256
`f4b545bf1936c4e90bed1cc07a6852b1be37e1667007ab4736d800cc18e9f9b3`).
Both downloaded wheels matched those lockfile digests. In the pinned in-memory
runtime, `database.py:99-116` stores a UUID-keyed persistent attempt counter,
and `ops.py:2339-2369` increments it when a pending run becomes running. The
pinned API's `worker.py:223-245` uses the attempt to enforce
`BG_JOB_MAX_RETRIES`; `stream.py:246-260,282` records the attempt in run
metadata and the stream response. This is execution state, not an empty-file
marker. Dropping a nonempty counter could change retry and observable stream
behavior. These source observations do not by themselves define a safe mapping
from old run IDs and attempts to Quantum execution state.

The same pinned `langgraph-runtime-inmem==0.30.0` wheel shows another
preservation case: `ops.py:2690-2724` removes a run from `ops.runs` but does not
remove its UUID from the retry counter. The wheel's ordinary per-run counter
update is the claim-time increment at `ops.py:2366`; `database.py:138-145`
clears all counters when the entire in-memory connection is cleared. A stopped,
otherwise valid source can therefore have a counter for a run no longer in
`ops.runs`. The separate synthetic #2136 test with an empty ops file and a
nonempty retry counter models this shape and correctly refuses it. This is
not evidence that every such source can be resumed, but it rules out a
lossless one-to-one mapping that keeps only counters joined to current runs.

QuantumAgent's target `Run.attempt` starts at 1, represents the next attempt
while pending, and increments when a running orphan is requeued
(`model.rs:303-317`, `runs.rs:2511-2539` in its current main). The v2 counter
instead records the number of claims already made. A direct copy of a v2
pending run's count into `Run.attempt` would repeat an attempt number; a
running row has a different recovery path, and the counter alone cannot
derive target `drains` or `resume`. Before allowing nonempty counters, qualify
pending, running, finished and deleted run cases at the retry limit, including
restart and stream metadata. Preserve or explicitly account for orphan
counter entries in the receipt; do not silently discard them during import.

Separate PR #2136 teaches the decoder to read a protocol 2 UUID key and the
zero-argument empty `bytes()` reduce. A synthetic nonempty retry source then
reaches the explicit `contains unmapped data` refusal before target connection,
with its original bytes preserved. #2136 does not migrate the counter or the
nonempty `runs` collection; the installed measurements in this document have
not been rerun against it.

Answering **No, start fresh** works after the refusal. The new server then
returns 404 for the old thread. The Python store is left unchanged.

### 2. The candidate does not start on an installed home

```text
Error response from daemon: No such image: decepticon-public-web:local
```

`start` and `serve` enable the `openshell` profile, which includes
`openshell-public-web-image`. That service builds from
`containers/public-web.Dockerfile`, which an installed home does not have, the
launcher passes `--no-build`, and the release workflow publishes no such image.

To measure the rest, `--gateway-image-workaround alpine:3.20` tags an unrelated
image under that name. It only satisfies startup; public web access through
OpenShell was not exercised.

### 3. The API on port 2024 now requires a token

`POST /threads/search` without a token returns 401. With
`DECEPTICON_QUANTUM_API_TOKEN`, which the launcher adds to `.env`, assistant
search, thread creation and a chat run succeed. Other LangGraph API routes were
not compared.

### 4. Rollback does not carry new work back

Both rollback methods (putting the old launcher and files back in place, and
restoring the pre-upgrade backup into a new root) reopen v2.2.2 with identical
conversations and kept workspace files. A thread started on the candidate lives
only in Postgres and returns 404 on v2.2.2.

The candidate appends to the engagement's `events.jsonl`; earlier lines are kept.
It comments out the three stock LM Studio lines in `.env` and saves a backup.

## Running it

Needs Linux, Docker with Compose, the repository with tag `v2.2.2`, access to
GitHub and `ghcr.io` (including `pkg-containers.githubusercontent.com`), the
v2.2.2 images, and candidate images tagged
`ghcr.io/bittersecurity/decepticon-{quantum-agent,litellm,skillogy,sandbox,openshell-gateway}:<tag>`.
Run one copy at a time: the OpenShell gateway uses fixed host ports.
The model stub binds the host's outbound IPv4 address and verifies access
from a disposable Docker container before touching the old installation.
Use `--stub-host <host IPv4>` if that route is not reachable from Docker;
the selected address must belong to the host. The probe requires a local
`alpine:3.20` image. A failed image or stub preflight writes `report.json`
and leaves the old installation uncreated.

```sh
(cd clients/launcher && go build -ldflags \
  "-X github.com/BitterSecurity/Decepticon/clients/launcher/cmd.version=3.0.0-dev" \
  -o /tmp/decepticon-candidate .)

python3 scripts/qualification/v222_upgrade_rollback.py \
  --launcher /tmp/decepticon-candidate --tag 3.0.0-dev \
  --report-dir /tmp/upgrade-report
```

Add `--dataset state-only` or `--restart-before-upgrade` for the other two cases.
The script writes `report.json` with an `outcome` and a log per launcher command.
Only `passed` exits 0. A failed check exits 1 even when other checks are blocked.
When the only outstanding checks are blocked, the result is `blocked` and
the exit code is 2. Blocked checks carry `passed: false` and `blocked: true`.
Before installation the harness requires an unused directory and checks for
existing containers, volumes and networks with its generated Compose project
label. A collision stops the test before it can manage that project. By
default it removes resources bearing the prepared project label and checks
again. A failed removal or an incomplete check fails qualification. Use a
dedicated Docker host and keep other workloads out of the generated project.
`--keep` skips resource removal and its verification. The local
`/tmp/decepticon-rollback-*` directories contain private test data and
backups and remain after the run.

The current script has no local public-web image workaround: the candidate
must start from the versioned `decepticon-sandbox` image shipped with its web
CLI. A client without the installed Quantum API token must receive 401; the
authorized client must still complete the API checks. Work started on the
candidate must remain readable after rollback for that preservation check to
pass. Before installing the disposable old release, the script checks that
the five required candidate images are present locally and records their
immutable local image IDs in `report.json`. Those IDs identify what this host
ran; they do not establish a GHCR digest or prove which source built an image.
The historical results above predate these script changes and cannot qualify
a newer candidate.

For a source candidate, `.github/workflows/installed-upgrade-qualification.yml`
runs the same harness on a disposable Ubuntu Docker runner when the workflow or
harness changes. The build and local image checks share the same list of
candidate images, including the OpenShell gateway. The job builds the launcher
and checks import, starting fresh, and refusal of an unapproved legacy scope
on separate installations. The job preserves only `report.json` as an artifact, without
the throwaway installation home, backup archives, or command logs. A failed
run is evidence of its recorded refusal, not a release qualification. Even a
passing source run would need separate downloaded release artifact and GHCR
digest qualification under `RELEASE.md`.

## Not covered

Windows and macOS, a real model, the interactive CLI session, web, C2 and BHCE
profiles, custom assistants, crons, Store items, an interrupted migration, and
the published v3 images, which do not exist yet.

## Rebase review, 2026-12-29 KST

The two PR #2119 commits were replayed on Decepticon `main`
`64b1e9af26bca25162e4761b95b93c98d115a091`. Only the root CHAGELOG
entry conflicted; both Proposed entries were retained. The test script and
the historical measurements above were not changed. Local Ruff check,
Ruff format check, Python compilation, CLI `--help`, and Git whitespace check
passed on the rebased head.

No candidate Decepticon images were present in this cloud Docker image store.
The installed upgrade and rollback test was not rerun on this head. The
measurements above remain explicitly tied to `2b567789` and cannot qualify
the current candidate. PR #2133's public-web release image work is still
separate and has not been published or exercised by this test.

## Latest source review, 2026-12-29 KST

The harness was replayed on `main` `e84f3833`. The `#2133` statement above
records the earlier review; `#2146` subsequently packaged the Rust web CLI in
the released sandbox image and removed the separate public-web image service.
The harness no longer supplies a fake local image after a failed `serve`.
It also expects the intended 401 response for a client without the Quantum
API token, while continuing to require authorized API access. Candidate-only
work still must survive rollback to pass the preservation check. No installed
upgrade or rollback measurement was run on `e84f3833`; all results in the
table above remain historical.

## Current source review, 2026-12-30 KST

The harness was rebased onto `main` `4a2fe170`. The root changelog conflict
retained the current main entries and this PR's Proposed entry. The current
script passes local Ruff check and format, Python compilation, CLI `--help`,
and Git whitespace checks. A preflight run with a deliberately absent
`3.0.0-dev-missing` candidate tag failed before creating an installation,
recorded the missing Quantum agent image in `report.json`, and left no test
installation root. The local Docker image store has no candidate images for
the Quantum agent, LiteLLM, Skillogy, or sandbox, and the overlay has about
66 MiB free. No installed upgrade or rollback run was performed on this head.
The old `2b567789` measurements remain historical and do not qualify an RC.

## Hosted installed source run, 2026-12-30 KST

The exact PR head `5247cbf2460f3f96b5ea4b32a7f5231a330eef28` ran the
[installed upgrade workflow](https://github.com/BitterSecurity/Decepticon/actions/runs/52597634889)
on an isolated Ubuntu 24.04 runner. The four candidate service images and
launcher built from that checkout, and the published v2.2.2 installer succeeded.
The model stub was reached from Docker. The old stack started, created a thread,
completed an ordinary chat run, stopped, and archived its home and volumes.

The harness reported **33 passed, 4 failed**:

| Failed check | Measured result |
| --- | --- |
| `decepticon migrate` keeps saved conversations | The selected Python checkpoint preflight refused unsupported SOURCE data before target creation. The launcher surfaced the safe generic error, so this run did not expose the helper's private first-refusal detail. |
| Candidate reads the saved conversation | The old thread returned 404 after choosing `No, start fresh`. |
| In-place rollback reads candidate-only work | The candidate's new thread returned 404 on v2.2.2. |
| Backup rollback reads candidate-only work | The same new thread returned 404 in the restored v2.2.2 install. |

The candidate server started without a separate public-web image, its API
required a token, and an authorized new chat run completed. Both rollback
methods reopened v2.2.2 and read the original conversation identically;
operator `.env` values and earlier workspace files remained. The current
source hash and target database absence were not measured directly in this
hosted run. It does not qualify migration, candidate-only work preservation
through rollback, a real model, or published candidate image digests.

The next harness revision hashes the seven stopped v2 checkpoint files through
a read-only Docker volume mount before migration, immediately after the
migration attempt, before the in-place rollback restart, and immediately after
backup restoration. It refuses to continue when a source volume has the wrong
Compose ownership label or when bytes differ. A disposable seven-file Docker
fixture confirmed stable hashes and detection of one changed file; a separate
wrong-owner volume was refused before reading its files. These new
assertions were added after the hosted run above; they do not retroactively
establish source byte preservation for `5247cbf2`.

## Hosted source-byte preservation run, 2026-12-30 KST

The exact PR head `54eb4074979262763e462140da6d3718033caf5d` ran the
[same installed workflow](https://github.com/BitterSecurity/Decepticon/actions/runs/52603325783)
on a new isolated Ubuntu 24.04 runner. The four source candidate images and
launcher built, the published v2.2.2 installer succeeded, the old stack
completed an ordinary stubbed chat run, and the stopped installation was
archived. The harness reported **45 passed, 4 failed**.

The stopped v2 source volume had the expected Compose owner. All seven
checkpoint/store files were hashed through a read-only mount. Their SHA-256
values matched immediately after the refused migration attempt, after the
candidate's new chat and before in-place rollback restart, and in the
separate restored volume before backup rollback restart. Both v2 rollback
paths reopened the original conversation identically and accepted new writes.
These checks establish byte preservation for this synthetic installed source
and backup, not a target import or successful resume.

The four failed checks were the same as in the preceding run: migration
refused unsupported SOURCE data before target creation; the old thread was
404 on the candidate after choosing `No, start fresh`; the candidate-only
thread was 404 under both restored v2.2.2 installations. The launcher only
surfaced the safe generic preflight refusal. This run did not directly query
the target database before startup or expose the helper's private first
refusal. It does not qualify migration, candidate-only work preservation
through rollback, or published candidate artifacts.

The next harness revision invokes the candidate helper's read-only
`run-catalog` on the stopped synthetic v2 volume and records only aggregate
run statuses, retry counter count, and orphan counter count. It checks the
catalog's seven source digests against the independently measured SHA-256
values before attempting migration. The helper's synthetic fixture decoded
one pending run, two counters, and one orphan without emitting private
payload text. The ordinary-chat installed source still needs this inventory
measured on the new head; no run/retry data is discarded or imported by this
diagnostic step.

The subsequent harness revision also returns the original project to the
candidate launcher after testing both v2 rollback paths. It checks whether
the candidate's completed conversation is still readable from the retained
Quantum volume. This distinguishes an in-place rollback's v2 API incompatibility
from loss of the candidate's stored data. The backup restored into a different
project was captured before that candidate conversation existed, so it cannot
contain it. Neither recovery observation would make candidate work readable by
v2.2.2 or qualify the rollback gate on its own.

The in-place v2 rollback additionally writes and reads back a new synthetic
conversation before re-upgrading the original project. The candidate must read
that conversation too. This probes the opposite direction: work created during
the rollback must not silently disappear when the candidate restarts. A prior
"No, start fresh" decision must not be treated as evidence that later v2 writes
were imported. The original v2 source's seven files are hashed after its
rollback-era write and again after the candidate is stopped; those hashes must
match. These new assertions still need a hosted installed result.

## Hosted run and retry inventory, 2026-12-30 KST

The exact PR head `c61320d3b2ba91798a9bc0af2c60fb39b8631091` ran the
[installed workflow](https://github.com/BitterSecurity/Decepticon/actions/runs/52610940151)
on an isolated Ubuntu 24.04 runner. Four candidate images and the launcher
built from that checkout. The published v2.2.2 installer started, created a
thread, and completed an ordinary chat against the isolated model stub. The
stopped source contained **one `success` run and one retry counter**, with no
orphan counter. The candidate helper's seven source digests matched the
independent read-only SHA-256 inventory. The harness emitted only these
aggregate counts; it did not retain run IDs or payloads in the report.

The run reported **49 passed, 4 failed**. The same four product checks failed:
the selected helper refused unsupported source data before target creation,
the original conversation was 404 on the candidate after an explicit fresh
start, and the candidate-only conversation was 404 under both v2 rollback
installations. The seven original files were byte-identical after the failed
migration, before the in-place rollback restart, and in the restored backup
volume. Both v2 rollbacks reopened the original conversation identically and
accepted new writes. The helper's private first-refusal detail and target
database absence were not measured directly in this run. This is a source
candidate test, not qualification of a downloaded v3 artifact or image digest.

The rollback-era v2 write and candidate re-entry checks described above were
added after `c61320d3` and are not included in these 49/4 results.

## Hosted rollback re-entry run, 2026-12-30 KST

The exact PR head `8e82030936c9d7ad98770b4edc8263f1be9a624f` ran the
[installed workflow](https://github.com/BitterSecurity/Decepticon/actions/runs/52615962579)
on another isolated Ubuntu 24.04 runner. Four candidate images and the
launcher built from that checkout; the published v2.2.2 installer completed
an ordinary chat against the isolated model stub. The stopped v2 source again
had one `success` run, one retry counter and no orphan counter. The helper's
seven hashes matched the independent read-only source inventory.

The harness reported **62 passed, 5 failed**. Migration still refused the
populated source on this older helper. The saved v2 conversation returned 404
on the fresh candidate. A candidate-created conversation returned 404 during
both v2 rollback paths, but it was still readable when the original candidate
project restarted after the in-place rollback. Thus the 404 on v2 is an API
visibility limit, not proof that its Quantum record was deleted. The v2.2.2
rollback accepted, saved and read a new conversation, but that conversation
returned 404 on the candidate's subsequent restart. The original seven v2
files were byte-identical after the refused migration and before rollback;
their post-rollback-write hashes were also byte-identical after candidate
re-entry. No later v2 write was erased, though it was not visible through the
candidate API. These five product checks still fail the installed gate.

The successful-run import and empty-written-thread bridge correction below
were committed after this hosted run, so its 62/5 result cannot qualify them.

## Local terminal-run import proof, 2026-12-30 KST

The installed run inventory above exposed a real `success` run and one retry
counter, which the old migration helper rejected before target creation. The
candidate helper now maps only fully described, successful v2 runs with a
matching positive retry counter. It refuses active, unknown, incomplete and
orphaned run data before target writes. It writes the terminal run through
Quantum's `PgMeta` API and compares the API readback with the stopped SOURCE
during `migrate` and later `verify`. Empty written threads no longer ask the
bridge planner for a nonexistent root checkpoint.

On a disposable PostgreSQL 16 database, a stopped synthetic v2 store with all
21 system assistant seeds, one empty written thread, one successful run and a
retry count of two passed `preflight`, `migrate`, `verify` and Quantum API
`run_of_thread` readback. All seven source files kept their SHA-256 values.
Changing the migrated run's `attempt` directly in PostgreSQL made `verify`
fail with `migrated terminal run differs from SOURCE`. The regular migration
helper suite passed 24 unit and 15 CLI tests; 11 PostgreSQL-specific tests
remain deliberately ignored without their separate fixtures. The new
disposable database test passed explicitly and is selected in the Rust CI
job. Rust formatting, Clippy and workflow `actionlint` passed locally.

This synthetic proof does not establish that the installed v2.2.2 chat's
actual checkpoint and run shapes migrate. The installed workflow must run
against the exact candidate head and report that result. The test database is
disposable; no operator data or existing PostgreSQL database was modified.

## Hosted terminal-run candidate, 2026-12-30 KST

The exact PR head `1b94b48dfed74d5e26496e0ed5bf79aeb149601d` passed
[full CI](https://github.com/BitterSecurity/Decepticon/actions/runs/52622768966):
38 successful jobs, one intentional duplicate security-scan skip, zero
failures. The Rust job actually ran and passed the new disposable PostgreSQL
terminal-run import and target-tamper verification test.

Its separate [installed v2.2.2 run](https://github.com/BitterSecurity/Decepticon/actions/runs/52622768934)
built all four candidate images and the launcher, then reported **62 passed,
5 failed**. The source had one `success` run, one retry counter and no orphan
counter, and the helper's seven source digests matched independent read-only
hashes. The launcher still reported `Python checkpoint preflight failed before
target creation` for the ordinary chat source; its safe generic error did not
identify the helper's first unsupported shape. After explicit fresh start the
old conversation was 404 on the candidate. Candidate-only work was 404 in
both v2 rollback installations but remained readable on the original
candidate project after in-place rollback. The v2 rollback-era conversation
was 404 after that candidate re-entry. All seven original source files were
preserved at the measured checkpoints. The local synthetic PostgreSQL result
therefore does not qualify the installed migration.

The next harness revision ran that same selected helper's read-only
`preflight` directly on the stopped disposable v2 volume before the launcher
asked for consent. It recorded a bounded, redacted first error while preserving
the launcher's private operator-facing error and keeping the source mounted
read-only with no network. It also required the expected one successful run
and matching retry counter so a fixture that stopped exercising this boundary
could not count as a passing upgrade.

The exact head `82f2e7cc9c6b6768df97e85696066a6c41ec466b` passed
[full CI](https://github.com/BitterSecurity/Decepticon/actions/runs/52629247878):
38 successful jobs, one intentional duplicate security-scan skip, zero
failures. Its separate [installed run](https://github.com/BitterSecurity/Decepticon/actions/runs/52629247855)
reported **63 passed, 6 failed**. The selected helper's first refusal was
`decode failed: terminal run metadata or kwargs is not plain JSON`. The same
source chat contained one successful run with one matching retry counter and
no orphan. Migration and the old-thread candidate read still failed, as did
candidate-only reads in both v2 rollback installs and v2 rollback-era work on
candidate re-entry. The extra failed assertion is the explicit helper
preflight, not a newly passing upgrade. This bounds the next investigation to
the run metadata/kwargs serialization, without exposing their contents.

The next diagnostic added a source-only inventory of non-JSON pickle kinds and
schema paths in those two fields. It hid arbitrary source keys and all
values, and left the fail-closed migration check unchanged. Local Rust
tests, Clippy, Ruff, and formatting passed.

The exact head `31016fae9328cc81862331e85466a4da34c9545a` passed
[full CI](https://github.com/BitterSecurity/Decepticon/actions/runs/52632125005):
38 successful jobs, one intentional skip, zero failures. Its separate
[installed run](https://github.com/BitterSecurity/Decepticon/actions/runs/52632124948)
reported **63 passed, 6 failed**. The controlled v2.2.2 chat produced one
successful run, one matching retry counter, no orphan, and exactly one
non-JSON shape: `kwargs.config.configurable.<key>: global`. The selected
helper again refused before target creation; the old conversation was 404 on
the candidate after the explicit start-fresh choice. Candidate-only work was
404 in both v2 rollback installs but readable after the original candidate
project returned. Rollback-era v2 work was 404 on candidate re-entry. All
seven original source files matched independent hashes after the refused
migration and before each rollback restart, and did not change on candidate
re-entry. This result identifies a specific pickle type and location, not a
successful installed migration.

The follow-up diagnostic recognizes only pinned framework configuration keys
and public dependency class names. It still hides arbitrary keys, classes,
values, and identifiers; it does not relax the run decoder. Its exact head
`8e966767c8c326b1c1c49a5406615fe1b4ec5430` passed
[full CI](https://github.com/BitterSecurity/Decepticon/actions/runs/52639302456)
with 38 successful jobs, one intentional skip and zero failures. The separate
[installed run](https://github.com/BitterSecurity/Decepticon/actions/runs/52639302308)
reported **63 passed, 6 failed**. Its one successful run and matching retry
counter contained `kwargs.config.configurable.<key>: global
langgraph_api.metadata.incr_nodes`; the selected helper still refused it.
The six failures were the helper preflight, upgrade migration, original
conversation readback, two candidate-only rollback reads, and rollback-era
conversation readback on candidate re-entry. The seven SOURCE hashes remained
stable at the measured points. This is a failed installed migration.

The pinned `langgraph_api` 0.10.0 `stream.py:254-256` adds
`configurable["__pregel_node_finished"] = incr_nodes` while executing a local
graph. The pinned `langgraph_runtime_inmem` 0.30.0 store retains the same run
kwargs object. A completed run's node-count callback is process-local and
cannot be represented in JSON or invoked after migration. The next candidate
removes only this exact function reference at that exact framework path from
successful terminal-run kwargs. Other non-JSON values still fail closed.
The pickle reader also now distinguishes a global function/class reference
from a `NEWOBJ` instance, so a similarly named instance cannot pass as the
callback. A new unit test covers the accepted callback and rejects another
module, another path, and an instance. A Python protocol-2 fixture with the
same global callback passed `preflight`, `migrate`, `verify`, and Quantum API
readback on a fresh disposable PostgreSQL 16 database named
`pcm_run_global_hook_proof`. The target run retained its other config fields
and omitted only the callback. The regular helper suite passed 30 unit and
15 CLI tests; 7 unit, 1 CLI, and 3 separate PostgreSQL tests were intentionally
ignored. Clippy and formatting passed. These local tests do not qualify the
published v2 installation; a new exact-head installed result is required.

## Installed bridge verification, 2026-12-30 KST

The exact head `c15ff609b8ddf6090468eb9db9e825345978f8aa` passed
[full CI](https://github.com/BitterSecurity/Decepticon/actions/runs/52647219706):
38 successful jobs, one intentional skip, zero failures. Its separate
[installed qualification](https://github.com/BitterSecurity/Decepticon/actions/runs/52647219695)
reported **49 passed, 5 failed**. The ordinary published-v2 chat had one
successful run, one matching retry counter, and no orphan. The selected helper
`preflight` passed for the stopped v2 source, including its observed
`langgraph_api.metadata.incr_nodes` reference. The launcher then reached
target verification, where it failed with `migration bridge checkpoint differs
from SOURCE plan`. The migration attempt left the seven original v2 files
byte-identical at the independent hash check. Since a partial target had been
created, the launcher's subsequent start-fresh request refused existing target
tables, and `serve` refused to show an empty history. Both v2 rollback installs
started and read their original source history; candidate re-entry refused the
unacknowledged migration. The five failures were migration, start-fresh after
partial migration, candidate `serve`, candidate API reachability, and candidate
re-entry. No completed installed upgrade or rollback is claimed.

The pinned Quantum PostgreSQL Saver removes `writes` from new checkpoint
metadata when saving. The bridge planner had copied that field from the
historical source checkpoint, so its planned metadata differed from the
Saver's readback. A disposable PostgreSQL reproduction failed on precisely
that metadata comparison. The planner now omits the inherited node `writes`
from its **new synthetic bridge**. Historical checkpoints retain their exact
SOURCE metadata, including `writes`: the migrator checks the Saver's expected
serialized form, restores the old metadata on the historical target row, and
checks framework readback again. This keeps the bridge's semantics distinct
from the old checkpoint and leaves the later `verify` comparison strict. The
SOURCE decoder now checks historical metadata for PostgreSQL JSONB string
compatibility during preflight, before the target is created.

On fresh disposable PostgreSQL 16 databases, a synthetic bridge with source
node `writes` now round-tripped through the pinned Saver. A separate synthetic
v2 checkpoint fixture passed `preflight`, `migrate`, `verify`, Quantum thread
and checkpoint readback; the historical `writes` remained readable while the
bridge had no inherited `writes`. All seven SOURCE file hashes remained
unchanged. Removing the bridge marker directly from the target made `verify`
fail. A copy with a NUL string inside historical `writes` was refused by
`preflight` and by `migrate` before a target connection. These fixture checks
do not replace the next exact-head installed test.

## Installed bridge retry, 2026-12-30 KST

The exact head `451ef137ced11397f83847d539c97a9c0b25fd86` passed
[full CI](https://github.com/BitterSecurity/Decepticon/actions/runs/52654921637)
with 38 successful jobs, one intentional skip and zero failures. Its separate
[installed qualification](https://github.com/BitterSecurity/Decepticon/actions/runs/52654921627)
reported **49 passed, 5 failed**. The ordinary published-v2 chat again had
one successful run, one matching retry counter and no orphan; the selected
helper preflight passed. `decepticon migrate` still failed at `migration bridge
checkpoint differs from SOURCE plan`. The original seven SOURCE files were
byte-identical after that attempt. The partial target caused start-fresh,
candidate `serve`, and candidate re-entry to refuse; both v2 rollback installs
read the original conversation. The previous metadata `writes` correction
passed its synthetic test but did not resolve the actual installed mismatch.

The error currently combines checkpoint content, metadata and parent linkage
into one message. The next diagnostic reports only fixed schema field names,
boolean mismatch flags and counts of changed, extra and absent channel values,
including empty markers. It does not print thread IDs, channel names, values,
metadata or checkpoint content. A local privacy test and the regular helper
suite passed. The exact cause on the published source remains undetermined
until the next installed result identifies the differing field; no migration
or rollback qualification is claimed.

The pinned Quantum PostgreSQL Saver writes `empty` channel marker blobs but
omits them from `get_tuple().checkpoint.channel_values`. A disposable
PostgreSQL 16 test with a historical `empty` blob reproduced a bridge readback
mismatch: the source plan contained the marker, and the framework readback did
not. The verifier now compares the framework-visible projection while checking
that each historical `empty` blob's type and bytes remain present in PostgreSQL.
The same test passed after this change. A separate synthetic v2 SOURCE fixture
with an `empty` marker passed `preflight`, `migrate`, and `verify`, read its
historical metadata and current bridge through Quantum, and retained all seven
SOURCE file hashes. Tampering the target marker bytes made `verify` fail;
restoring them made it pass again. This identifies a real Saver normalization
case and preserves the original representation. The installed rerun is reported
below.

## Installed upgrade and rollback result, 2026-12-30 KST

The exact head `2e5736e925201dc76bd65f54a48c02dda685af70` passed
[full CI](https://github.com/BitterSecurity/Decepticon/actions/runs/52661510018)
with 37 successful jobs, two intentional skips and zero failures. Its
[installed qualification](https://github.com/BitterSecurity/Decepticon/actions/runs/52661520504)
reported **59 passed, 3 failed**. The published v2.2.2 installer completed a
chat run and preserved its run/retry catalog. The stopped SOURCE passed the
selected helper preflight. `decepticon migrate` completed, the candidate
started, and the migrated conversation read back with the same messages. A
new candidate chat run also completed and read back before rollback. The
seven original SOURCE files remained byte-identical after migration.

Both the in-place v2.2.2 rollback and the separate pre-upgrade backup restore
started, read the original conversation unchanged, accepted new writes, and
kept the workspace. Each returned 404 for the conversation created on the
candidate because v2.2.2 reads its Python checkpoint store while the new
conversation was written to the Quantum PostgreSQL store. After v2.2.2 wrote
a rollback-era conversation in the original project, candidate re-entry
refused with `SOURCE differs from migration receipt`; the receipt is bound to
the original seven SOURCE file hashes. These are three real cross-version
data-access failures, not failures of the empty-marker fix. No completed
rollback qualification, merge, or release is claimed. The rollback and
re-entry contract needs an explicit product design and corresponding live
verification before this PR can be made ready.

The next harness revision fingerprints the candidate thread's `lgs_thread`,
`checkpoints`, `checkpoint_blobs`, and `checkpoint_writes` rows inside the
installed PostgreSQL service after the new chat, then compares those counts
and SHA-256 digests while v2.2.2 runs in the original project. The SQL hashes
canonical JSON representations of complete rows in a stable key order and
returns only counts and digests. The harness keeps the digests in memory and
reports only pass/fail. This distinguishes v2's 404 from deletion or a change
in the candidate's stored logical row content.
A read-only check on an existing disposable PostgreSQL 16 Quantum database
returned stable fingerprints for its thread and historical checkpoints. The
exact head `cddb8706774f55af42edd7f7a79c59d5e1316c4e` then passed
[full CI](https://github.com/BitterSecurity/Decepticon/actions/runs/52672492134)
with 38 successful jobs, one intentional skip and no failures. Its
[installed qualification](https://github.com/BitterSecurity/Decepticon/actions/runs/52672491925)
reported **62 passed, 3 failed**. The candidate PostgreSQL row fingerprint
check passed while v2 ran in place, so the candidate thread and checkpoint
rows retained the same canonical logical content at the measured points.
The candidate-only thread still returned 404 in both v2 rollback installs,
and v3 re-entry still refused the changed SOURCE receipt after a v2 rollback
write. The new check does not turn a v2 404 into a passing rollback or prove
candidate work is included in a pre-upgrade backup.

An isolated diagnostic in the **separate backup restore** also submits the
candidate's current `values` through v2.2.2's documented thread creation
`supersteps` API, using the same thread ID. It runs after the candidate-only
404 assertion and does not alter the original project's Python source or the
rollback verdict. The report records only HTTP statuses, field counts and
equality booleans, never the state or messages. Acceptance of current values
would establish only a possible reverse transfer surface: it would not prove
historical checkpoints, run records, interrupts or later resume parity. The
pinned `langgraph-api 0.10.0` creates a thread
before applying `supersteps` and returns HTTP 201 if the state update fails;
the probe reads that partial thread too and does not count it as a transfer.

Exact head `df37d94c9c0cc877162b3d637014d9d7c6f03449` passed
[full CI](https://github.com/BitterSecurity/Decepticon/actions/runs/52679181122)
with 38 successful jobs, one intentional skip and zero failures. Its
[installed qualification](https://github.com/BitterSecurity/Decepticon/actions/runs/52679181104)
again reported **62 passed, 3 failed**. The candidate state was readable and
had 11 value fields. In the isolated backup restore, v2.2.2 accepted the
same-ID `supersteps` create request with HTTP 200 and read it back with HTTP
200. Its state had 24 fields. Message type and content matched, while the
entire values map and full message objects did not. This is evidence for a
possible reverse transfer of conversation content, not a complete state or
checkpoint conversion. Both original rollback 404s and candidate re-entry
receipt refusal still failed. The next diagnostic counts shared-field
differences without logging field names or values and asks v2 to continue
that copied conversation in the isolated restore. Neither probe is a product
rollback implementation or changes the failing checks.

Exact head `b76dda60f59e5457e2a68720a4a1b08d0554a6a5` passed
[full CI](https://github.com/BitterSecurity/Decepticon/actions/runs/52681578638)
with 38 successful jobs, one intentional skip and zero failures. It reported
**62 passed, 3 failed** in
[installed qualification](https://github.com/BitterSecurity/Decepticon/actions/runs/52681578599).
The isolated v2 copy again accepted and read the candidate state with HTTP
200. Of the 11 input fields, four were absent from v2 readback; v2 added 17
fields, and no shared non-message field changed. Message type and content
matched although complete message objects differed. In that restored copy,
v2 completed a further chat run with HTTP 200, kept the earlier message
content, and added a new answer. These results prove an available content
transfer and continuation path for this completed synthetic chat. They do
not prove that the four dropped fields were empty or dispensable, nor
preserve full checkpoint history, terminal runs, pending work or interrupts.
The original in-place and backup rollback 404s and candidate re-entry
receipt mismatch remained the three failures; no product rollback path was
implemented by the diagnostic.
The next isolated probe counts how many of the four omitted candidate fields
hold nonempty values, and whether `next` and `tasks` match after the v2
readback. It reports no field names or values. A zero count would still not
prove equivalence for checkpoint lineage, run history or other thread shapes.

Exact head `18624eadda26c51378651c7761fda54801e302ae` passed
[full CI](https://github.com/BitterSecurity/Decepticon/actions/runs/52683617806)
with 38 successful jobs, one intentional skip and zero failures. Its
[installed qualification](https://github.com/BitterSecurity/Decepticon/actions/runs/52683617664)
reported **62 passed, 3 failed**. The isolated v2 readback omitted four of
the candidate's 11 fields, including **one nonempty field**. It added 17
v2-only fields, including one nonempty field. Shared non-message fields did
not change; `next` and `tasks` matched for this completed conversation.
Message type and content matched, and the copied conversation continued with
another synthetic v2 chat run, but full messages and state values did not
match. HTTP 200 on the copy therefore does not establish lossless rollback.
The two original v2 rollback 404s and candidate re-entry receipt refusal
remain. The follow-up diagnostic records only the names of nonempty omitted
graph fields in this disposable synthetic conversation, never their values
or messages, so the missing state contract can be mapped or rejected safely.

Exact head `11b74bb2541c83ac0f6478ff9d1746e741d42bca` passed
[full CI](https://github.com/BitterSecurity/Decepticon/actions/runs/52690746718)
with 38 successful jobs, one intentional skip and zero failures. Its
[installed qualification](https://github.com/BitterSecurity/Decepticon/actions/runs/52690746737)
again reported **62 passed, 3 failed**. The four candidate-only fields were
identified; `skills_metadata` was the sole nonempty omitted field. The sole
nonempty v2-only field was `authorization_confirmed` (the diagnostic does not
distinguish `false` from `true`). Shared non-message fields remained equal,
and `next` and `tasks` matched in this synthetic case. Neither the meaning of
`skills_metadata` for custom skills nor the trust boundary for
`authorization_confirmed` is qualified by that readback.

The pinned QuantumAgent `SkillsMiddleware` registers `skills_metadata` as a
state channel. Its first agent hook populates that channel from configured
skill sources, and later model calls use it to render the skills list and
resolve pinned skills. A nonempty value is therefore execution state, not a
display-only field that a reverse converter can silently discard. Published
v2.2.2's different skills middleware does not provide that target channel in
the measured copy. A downgrade must retain the v3 checkpoint and verify a
protected preservation/return path for this field, or refuse the downgrade
before changing the active installation. The v2-only
`authorization_confirmed` field cannot be promoted into trusted approval from
checkpoint readback; the current launcher and RoE policy must supply that
decision. This source-level classification still leaves the actual value,
custom plugin behavior and interrupted states unqualified.

On 2026-12-30 KST, a local non-importing `plan-reentry BASELINE SOURCE TARGET`
prototype was exercised against a disposable PostgreSQL 16 database. It
accepted an unchanged v2 baseline plus one new independent thread and its
terminal run, preserved baseline `verify`, and rejected a colliding target
thread and a colliding run ID. The helper's 36 non-ignored unit tests and 15
non-ignored CLI integration tests also passed locally. This is eligibility
only: it neither imports new rows nor updates a generation-linked receipt.
The pinned QuantumAgent verifier opens `PgMeta`, whose connection path can
apply schema migrations. The common `verify` path now requires exactly the 41
pinned migration versions before that connection. A disposable target with
version 41 added was refused by both `verify` and `plan-reentry`; removing
version 40 was likewise refused, and version 40 remained absent afterward.
The additional version was removed explicitly by the test, not by either
verification command. These checks guard the measured schema mismatch cases;
they do not change the installed **62 passed, 3 failed** result or
qualify rollback, merge, or RC publication.
The planner runs baseline verification without printing its standalone success
message: the isolated collision cases returned failure with no success line
on standard output. The standalone `verify` command still reports its own
successful receipt check.

The exact remote head `fe611ae1` completed
[full CI](https://github.com/BitterSecurity/Decepticon/actions/runs/52698374935)
with 38 successful jobs, one intentional skip and no failures. Its separate
[installed qualification](https://github.com/BitterSecurity/Decepticon/actions/runs/52698374911)
reported **62 passed, 3 failed**. Both v2.2.2 rollback installations returned
404 for the candidate-only conversation. On candidate return, the launcher
refused the rollback-era v2 SOURCE change with
`SOURCE differs from migration receipt`. These are the same three functional
failures as the previous installed run. The non-importing planner was not
invoked by the installed launcher and cannot make this qualification pass.

## Rollback readback criteria after the 62/3 measurement

The two rollback paths previously checked only the HTTP status of the
candidate thread. They now compare the full ordered sequence of message
types and contents against the saved candidate conversation before any
diagnostic transfer. The three generations use different questions so that
a different thread cannot satisfy the check with the same fixture text.
Only the status and comparison result are reported for this check.
Matching these fields does not establish checkpoint, run, interrupt, or
authorization parity. The historical 62/3 result predates this change.

### Legacy workspace approval and readback coverage

[Run 52794286312](https://github.com/BitterSecurity/Decepticon/actions/runs/52794286312)
on `c19cdfd5` recorded 50 passes and three failures. With stdin closed, the
launcher refused the existing workspace scope, so the candidate API was
unavailable. Neither rollback path could test a candidate-only conversation.
The later restart refused a source changed by v2 writes. The failed readback
examples printed by the earlier unit test step were synthetic negative cases.

The earlier workflow ran two disposable installations with independent project
names, backups and reports. The unscoped chat has no target file. The legacy
case retains its original synthetic file and checks that unattended startup
refuses it. Neither run grants approval. A refusal still fails the legacy
startup and blocks full qualification. Testing the approved upgrade requires
an operator to review the exact bytes in a separate interactive run.
Both fixtures require the original ordered question and answer before backup.
A restart must match the baseline captured before restart.

### Read-only re-entry diagnostics

[Installed run 52801514662](https://github.com/BitterSecurity/Decepticon/actions/runs/52801514662)
on `c360e095` measured 63 passes and three failures without scope, and 52
passes and three failures with legacy scope. In the unscoped installation,
the candidate PostgreSQL row fingerprints survived in-place rollback but v2
returned 404 for the candidate chat on both rollback paths. The pre-upgrade
archive predates that chat. Restoring subsequent work requires an additional
source. Both runs refused re-entry after new v2 writes.

A local read-only PostgreSQL 16 replay exposed SQLSTATE 25006 when the
framework metadata constructor attempted CREATE TABLE during verification.
The helper now opens existing metadata for verification and retains normal
initialization for imports. The installed probe runs before the restored v2
server can write to the baseline. It mounts both synthetic sources read-only,
uses a read-only database session, and expects exactly one new independent
thread with no new runs. It rechecks the file hashes and any measured candidate
fingerprints. A valid plan never changes the receipt or grants re-entry.

The migration binary alone uses
[QuantumAgent e5c420de](https://github.com/BitterSecurity/QuantumAgent/pull/69).
The server and saved Work graph contract retain their previous pin. The
framework change requires separate review before this branch can merge.
No test here establishes compatibility for a changed server graph.

### Missing rollback counters

[Installed run 52821888791](https://github.com/BitterSecurity/Decepticon/actions/runs/52821888791)
on `997e56ba` found one completed run and one counter before upgrade in
both fixtures. After v2 reopened the source and saved another conversation,
one run and zero counters remained. Standalone preflight refused the source
before contacting PostgreSQL, and the planner refused the same missing count.

Only the planner may use the earlier count in memory. It verifies the original
source against the target receipt and journals, checks the digest of the
baseline operations file, and compares the full decoded run record by ID.
A present counter always takes precedence and a conflicting count fails the
baseline comparison. A changed row or new run without a counter is rejected.
Standalone preflight, migration and verification still require the source's
own counts. No files, target rows or receipts are repaired by planning.

### Collection mismatch diagnostics

The installed planner on `63a2cfe6` reached the non-thread comparison in
both installations. A mismatch still blocks re-entry. For each collection
the diagnostic reports baseline count, current count and changed common
rows, followed by fixed field categories. For example, `items=2/2/0[order]`
means the same two Store entries appeared in a different order. The helper
compares assistant IDs, Store namespace/key pairs and cron IDs internally.
No source identifiers, arbitrary field names or payloads are printed here.

### Repeated system registration on the first v2 restart

[Run 52833952160](https://github.com/BitterSecurity/Decepticon/actions/runs/52833952160)
reported the same difference in both installations. Of 21 assistants, 11
changed timestamps and version history. Ordering changed too. Neither fixture
had Store items or cron rows. This does not test nonempty Store or cron data.

The v2.2.2 lockfile pins langgraph-runtime-inmem 0.30.0 and langgraph-api
0.10.0. In the former, `database.start_pool` removes system entries from
the list it iterates. With the initial all-system roster this leaves every
second row. The latter registers graphs again with `if_exists="do_nothing"`.
For absent IDs, `Assistants.put` appends a current row and a new version 1.
Existing history remains in the versions list.

The read-only planner recognizes a single restart only when all original
IDs, versions, source ordinals and settings are accounted for. It verifies
the retained rows in order and checks every new timestamp against the prior
record and the appended version. The target must retain every original
version. A single description-only extension per assistant is checked
separately as described below. The installed fixture expects 11 v2
registration rows, one new independent thread and no new runs.
Missing records, configuration changes,
or edited history fail the comparison. This path never writes versions,
marks a receipt complete, or grants startup permission.

### Checking the candidate's assistant history

[Run 52839500599](https://github.com/BitterSecurity/Decepticon/actions/runs/52839500599)
accepted the registration plan in the legacy-scope fixture where startup was
refused. The unscoped fixture reached the target assistant check and failed.
The old failure text did not distinguish a query error from changed rows.

The planner reads the original roster and its version rows in a read-only
repeatable-read transaction. It reports missing rows and changed field
categories separately from connection, query and decoding failures. Target
counts cover only IDs from the verified baseline. A journal-authenticated
description edit can pass ordinary verification and still conflict with
re-entry. Preserve both histories and inspect the changed fields before
attempting reconciliation. Neither history is overwritten by the comparison.

[Run 52848531944](https://github.com/BitterSecurity/Decepticon/actions/runs/52848531944)
found changes to 18 of 21 target assistants. Its positional comparison of
version arrays could report a changed creation time and ordinal when a new
version at ordinal zero sorted ahead of an imported row. The target diagnostic
now compares each assistant's versions by (version, ordinal). Added and
missing counts describe keys. Modified counts describe different payloads
at retained keys. A changed key therefore appears as one missing and one
added row. The field list describes the current records and history shape.
The installed check also compares the first v2 and candidate assistant
listings before the first candidate chat. These aggregate observations
cannot identify the writer or authorize a history merge.

### Rehearsing retry counter recovery

The v2.2.2 lock pins langgraph-runtime-inmem 0.30.0 and langgraph-checkpoint
4.3.0. In the former's database.py, start_pool loads the operations store
but registers the counter dictionary for flushing without loading it.
PersistentDict starts empty and writes its current contents on sync or close.
A local replay of the two classes from the lock-hash-checked wheels saved
attempt 3, reopened and closed without a new run, and found an empty
dictionary. Explicitly loading before close preserved attempt 3 in the
control. This isolates the persistence mechanism, independently of the
installed test.

The installed conversation fixture runs
`check-retry-recovery BASELINE SOURCE TARGET` against two stopped read-only
volumes and a read-only PostgreSQL session. It verifies the pre-upgrade
backup against the receipt and journals and requires an empty retry dictionary,
at least one baseline run and identical complete run records by ID. A
missing file, any existing counter, or an unmatched run blocks this check.
The helper replaces only the retry file in a private temporary copy with
the verified baseline bytes. Ordinary preparation without counter fallback
must reproduce every decoded collection including attempt numbers. It
removes the temporary copy and rechecks both source manifests before
reporting success. The standalone source check still runs and reports its
own failure. This rehearsal neither repairs the live source nor authorizes
database re-entry, assistant history reconciliation or rollback.

### Keeping a verified recovery copy

On Linux, stop both installations and preserve the original stores. Use
the same receipt, journal keys and read-only PostgreSQL connection as
`check-retry-recovery`. Choose a private mode 0700 directory outside both
inputs, with no symlink components. Treat the output as sensitive chat data.

```sh
parent=$(mktemp -d) || exit 1
copy=$(python_checkpoint_migrate stage-retry-recovery \
  "$BASELINE" "$SOURCE" "$TARGET" "$parent") || exit 1
python_checkpoint_migrate preflight "$parent/$copy"
```

Each successful call prints only a generated relative path ending in
`/recovered`. Only use that path after a zero exit status. A process
interruption can leave partial temporary files. Keep those separate.
The helper checks the full file hashes against the stopped source with
only the verified backup counter file substituted. It also compares the
decoded data and rechecks both input stores and the stopped target before
naming the output. The installed test uses a private tmpfs and runs preflight
in a fresh process. The original standalone preflight remains independent.
No command here installs the copy, updates a receipt or starts a service.

### Planning separate assistant histories

In [run 52867877784](https://github.com/BitterSecurity/Decepticon/actions/runs/52867877784)
the candidate retained all imported version rows and added 18. The rollback
source independently appended 11 registration rows. The planner now indexes
versions by assistant ID, version and ordinal. It requires the original
payload at every baseline key on both sides. Other keys must be disjoint,
even if the payloads happen to match. Both ordered histories must be readable
from that index with their original current records kept separate.

For the first v2 restart only, each authenticated target default may retain
its original record or add a single version 2 at ordinal zero. The only
permitted changes to the current record are the description, version number
and a strictly later update time. The entire new version must equal the
framework projection of that current record. This does not attribute edits
to a particular writer. A changed setting, rewritten original version,
deleted assistant or colliding thread or run still blocks the plan.

The installed unscoped fixture requires exactly 18 such target extensions,
11 v2 registrations, one new thread and zero new runs. The legacy fixture
requires no target extension. This is an in-memory check for the original
roster on stopped systems. Journal verification and the comparison snapshot
are separate transactions. It does not archive the records, select a shared
current version, replace a receipt, import a thread or permit startup.

### Persistence after an explicit v2 replay

The backup fixture records the ordinary rollback read before attempting any
replay. Only a 404 in the disposable unscoped restore triggers the synthetic
chat replay. It cannot turn the original failed read into a pass. A partial
201 response fails the replay check even if some state is readable.

Before sending another stub turn, the harness stops and starts the restored
v2 server and requires a different Docker start time for the same Compose
project and service. It checks the checkpoint object and thread identity,
full message objects and all v2 values against the immediate v2 read. Both
snapshots must have empty next and task lists and an explicit boolean false
for authorization. Missing or ambiguous values block continuation. The
follow-up must retain both ordered turns without granting approval.

These checks measure persistence of the v2 representation. They do not
establish equivalence to the candidate state, preserve omitted skill metadata
or restore the candidate checkpoint history. Only fixed field categories
and aggregate outcomes are reported.

### Reading the retained candidate checkpoint

In the unscoped fixture, after v2 has written to its own store and stopped,
the harness opens only PostgreSQL. It runs `check-retained-chat TARGET`
with a read-only session and no mounted source volumes. The API reference
travels on stdin (maximum 4 MiB). The check requires the original thread
and latest root checkpoint IDs, full messages and nonempty skill metadata.
It uses the pinned PostgreSQL saver and the same message expansion as the
state API. A different latest checkpoint, missing channel or changed value
fails. The check never prints the supplied IDs, messages or skills.

This measures whether the selected channels are still decodable after
rollback. The pre-existing row fingerprint comparison covers other stored
rows. Neither check starts the candidate server, changes a migration
receipt, imports a rollback-era conversation or proves graph resumption.

### Independent import of the recovered v2 generation

The conversation fixtures require successful counter recovery and re-entry
planning before the additional import. The unscoped fixture also requires
a match against the retained candidate checkpoint. An isolated PostgreSQL
17 container uses an anonymous volume, no host ports, no external network
and fresh test credentials. It never receives the original target URI.
Both source volumes are read-only. Two independent helper containers each
rebuild the seven files in tmpfs, substitute only the verified pre-upgrade
counter file and check both input manifests and the staged file hashes.

The first helper migrates both v2 conversations into the empty scratch
database. For the unscoped fixture, a read-only snapshot exports one idle
candidate thread from `lgs_thread` with its `checkpoints`, `checkpoint_blobs`
and `checkpoint_writes`. A single transaction inserts these rows only into
the disposable database. It assigns a local thread sequence, compares every
other projected field and aborts on a mismatch. A second attempt must fail
with a thread collision. Run and approval tables stay outside this copy.

After restarting PostgreSQL, the second helper verifies the recovery receipt
and journals under a read-only session. A separate query checks the rollback
thread's message roles, order and content. For the combined fixture, the test
also compares the candidate rows again and decodes messages and skill metadata
against the original API response. It removes its own container and anonymous
volume and leaves both input stores and the candidate receipt unchanged.
This rehearsal does not switch startup databases or prove run resumption.
