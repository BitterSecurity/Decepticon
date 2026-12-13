# Rust KG slot integration — 2026-12-07

## Scope

The Quantum API server now creates an optional KG service bundle when any
`DECEPTICON_NEO4J_*` setting is present. It initializes the canonical Neo4j
writer schema and the summary reader before constructing role graphs. Missing
required credentials or a failed Neo4j connection now emit one bounded warning
and omit the entire KG bundle. An empty `DECEPTICON_NEO4J_DATABASE` selects the
`neo4j` default. Without an available KG bundle, the role graphs compile
without KG tools or context and the KG slot prompts state that those
capabilities are unavailable.

The standard role contract gives the `kg` slot to `analyst`,
`contract_auditor`, and `ad_operator`. Those roles receive the existing
`KgContextMiddleware` in contract order and the `kg_record` tool with a role
name supplied by the server. The tool derives engagement scope from trusted
run state. When the server also has an OpenShell workspace resolver configured,
the same roles receive `kg_ingest` for workspace scanner artifacts. The
resolver checks admission for each run when the tool accesses the backend. The
StateBackend fallback does not expose this file tool. When Neo4j is configured
without OpenShell, those roles retain `kg_record` and KG context. The rendered
prompt states tool availability in either partial configuration. Other standard
roles and planning/plugin graphs receive no KG tools or context. The six plugin
graphs remain inactive.

## Verification

Tests used Rust 1.100, locked public registry dependencies, the existing Cargo
target, two Cargo jobs and the shared build coordinator.
Windows C: was approximately 19.8 GiB free during the original checks and
16.5 GiB during the previous post-merge checks. Those checks used `main` at
`fabb41931e6eb6abffed58c717ae97c53029b6d7`, including the merged Rust
scanner-output parsers, API document parser and unregistered ingest tool from
PRs #1280–#1282.

| Check | Result |
| --- | --- |
| Standard role slot test | 1 passed; exactly Analyst, Contract Auditor and AD Operator receive `kg`. |
| Server KG registration selection test | 1 passed. The production `build_with_mode` selection function chooses `kg_record` and `kg_ingest` for exactly those three roles only when Neo4j and an OpenShell resolver are configured; with Neo4j alone it chooses only `kg_record`, and with no Neo4j it chooses neither. This checks role selection, not per-run admission or a live OpenShell file transfer. |
| Rust `kg_ingest` tool Quantum graph test from PR #1282 | The existing test exercises a constructed tool through a Quantum graph and checks its `kg_ingest` tool call. This checks tool execution separately from this server's role registration. |
| Live Quantum graph with Neo4j 5.26.28 | 1 passed. Analyst called real `kg_record`, created one Host scoped to engagement A, kept engagement B empty, and persisted trusted `created_by=analyst` and `source_episode_id=kg-live-1`. The next graph invocation exposed the refreshed one-node summary to the model. |
| Local server without Neo4j settings | `/ok` returned HTTP 200 and `/assistants/search` returned HTTP 200 with the default in-memory API store. |
| Local server with Neo4j 5.26.28 | `/ok` returned HTTP 200 and `/assistants/search` returned HTTP 200 with 21 assistants, including Analyst, Contract Auditor and AD Operator. The disposable Bolt container was stopped after the probe. |
| Analyst HTTP API run with Neo4j 5.26.28 and a local mock OpenAI model | `/runs/wait` returned HTTP 200 with four messages, including a `kg_record` tool result. The mock saw `kg_record` in both model requests. Neo4j returned one Host with `engagement=kg-api-a`, `created_by=analyst`, and `source_episode_id=kg-api-1`. The disposable model and Bolt servers were stopped after the probe. |
| Partial Neo4j settings | Before the optional-KG correction, a server with only `DECEPTICON_NEO4J_URI` exited 1 and reported `missing required DECEPTICON_NEO4J_USER`. The corrected current source has not yet been measured on a running server. |
| Partial Neo4j server integration test | `runtime/quantum-agent/tests/kg_partial_startup.rs` passed on the current merged source. It launches the actual `server` binary with only the Neo4j URI, an isolated model key, a forced model, and an in-memory API on a loopback port. It checks `/ok`, Analyst registration through `/assistants/search`, and one bounded missing-user diagnostic. It does not invoke an Analyst run or inspect the model tool inventory. |
| Full `cargo test --locked --all-targets` | Passed on the `fabb4193`-based source: 351 library, 2 reference binary, 2 server binary, 4 time-window binary and 1 operator API test passed; 8 opt-in tests ignored. |
| `cargo check --locked --all-targets` and `cargo clippy --locked --all-targets -- -D warnings` | Passed on the `fabb4193`-based source. |
| Rustfmt and `git diff --check` | Passed on the `fabb4193`-based source. |

The branch merged `main` at `69fd2b05` in commit `8bee9fbb`, then merged
`main` at `299db997` in commit `7426c60c`. Its plugin role tool selection
calls `roles::tools_for_role`; a read-only review found no obvious plugin tool
regression. On the second merged source, locked offline `cargo test
--all-targets --quiet` passed 354 library tests with seven ignored, two
server, three reference, four time-window, one partial Neo4j startup and one
operator API test. All-targets Clippy with `-D warnings` passed. Rustfmt and
`git diff --check` passed after the merge. The optional-KG correction and
partial-configuration server test are included in these results.

The live test used the cached `neo4j:5.26.28-community` image in a disposable
loopback-only container on Bolt port 17692, with tmpfs data/logs and a 2 GiB
memory limit. It ran with `DECEPTICON_KG_SLOT_LIVE_TEST=1` and the three
`DECEPTICON_NEO4J_*` connection values. The test is ignored in normal runs;
it must target a disposable loopback database.

The earlier live Neo4j/API measurements above covered `kg_record` and context;
they did not execute `kg_ingest`. A current-source OpenShell file-ingest run
remains outstanding. The merged bridge still limits the `/download_files`
response to 8 MiB, which can reject a base64 JSON envelope for an otherwise
allowed 16 MiB source file. The 2026-12-13 branch correction raises only
`/download_files` responses to 24 MiB in both the Rust transport and the
Python workload bridge. Other routes keep their 8 MiB limits. The corrected
source still needs a current-image OpenShell transfer measurement.

The full Docker image build remains a required integration gate before a PR
can be called ready. It was not started with 9.86 GiB free on C: because the
final image's disk growth has not been measured. The parent migration task
owns the image and end-to-end API gate after this source unit is integrated.

On 2026-12-08, the branch merged main `b7af821d` (model output-cap parity)
in commit `5dd26294`. The KG server and model factory changes merged without
a source conflict; only `CHAGELOG.md` required a resolution. Rustfmt and diff
checks pass on this head. The shared build policy now admits work with at
least 5 GiB free on C:. At branch head `168505ac`, seven KG context tests
passed and one disposable Neo4j test was ignored. Locked
`cargo +1.100 test --all-targets -- --test-threads=1` passed, including the
partial Neo4j startup test. All-targets Clippy with `-D warnings` passed.
At that stage, the final Docker image and live OpenShell ingest were unmeasured.

## Compatibility limits

This wires the Rust Quantum API graph only. The current default Python
LangGraph service and CLI/TUI path are not switched by this unit. Plugin-specific
KG graph tools remain pending. This unit does not establish v3.0.0 CLI/TUI parity
or qualify a release.

## Latest main source integration (2026-12-08)

Merged remote main `75e3f1ddf7b928fa3d05ddd511999d7600badfc8`
into the clean #1300 task branch without force push. Only `CHAGELOG.md`
conflicted; the proposed KG entry and newer merged history were retained.
On combined code head `7e40f685`, Rustfmt, locked Cargo metadata without
builds, and `git diff --check` passed. Earlier Cargo and Clippy results
predate this merge.

Windows C: free space was 5,234,475,008 bytes after the source checks,
below the user-set 5 GiB build admission. Current-source Cargo, live
Neo4j/OpenShell ingest, final image, and CLI/TUI behavior remain
unmeasured. This PR remains a draft.

## Current main integration and download boundary (2026-12-13)

Merged remote main `2248489db3db1be6f77829a77600186c860e3000`
without rewriting branch history. The merge keeps both the KG role middleware
and the newly merged budget middleware; `CHAGELOG.md` retains the unique KG
entry and main history. The bridge's 8 MiB ceiling was the root cause of the
16 MiB `kg_ingest` contract gap. The route-specific 24 MiB response ceiling
now accommodates a 16 MiB base64 artifact and bounded JSON envelope while
ordinary session routes remain at 8 MiB. The focused standalone Python
bridge test passed 2/2 on this source. Cargo, current-image OpenShell file
transfer, live Neo4j and API flow are pending the shared build slot and disk
headroom; this PR remains draft.

## OpsControl main integration (2026-12-13)

Merged main `3cc03b13aa70fd25ab4ebbc6839b9769550558cb` without
rewriting the KG branch. The merged graph builder preserves both the KG
context slot for standard specialists and the coordinator-only OpsControl
notification slot. The server registers OpsControl tools alongside the
coordinator's budget middleware and keeps KG tools under the three standard
specialist roles. Rustfmt and diff checks pass on the combined source. The
focused Python bridge boundary test passed 2/2 and its cached Ruff check and
format gates pass. Current-source Rust, Neo4j and OpenShell image/API tests
remain required before review readiness.

## Current-head Rust library result (2026-12-13)

The first latest-main library compile failed in the new download-boundary
test because an integer literal passed to `div_ceil` had no inferred type.
The test now uses an explicit `usize`; no production path changed in that
correction. The rerun through the shared build slot passed **393 tests,
0 failures, 10 ignored** on the combined OpsControl/KG source. It includes
the route-specific download response test, KG context tests, and coordinator
OpsControl tests. All-targets tests, Clippy, live Neo4j/OpenShell file ingest,
the current image and API flow remain required before review readiness.

The locked serial all-targets run subsequently passed on the same source.
It included **403 library cases (393 passed, 10 ignored)**, three server
registration tests for KG role and availability behavior, the real API
partial-Neo4j startup test, and the checkpoint, reference, time-window and
operator API targets. The ignored
`agent::tests::live_kg_slot_records_and_hydrates_the_next_quantum_invocation`
then passed 1/1 in 8.40 seconds against an isolated loopback Neo4j 5.26.28
container. That test records a synthetic observation in one Quantum call and
hydrates it into the next call. All-targets Clippy with `-D warnings` then
passed on this same source through the shared build slot. The current-image
API run followed below. OpenShell file ingest remained required at that stage.

The current-source Docker release image built through the shared slot from
`7589d23b`. Its image ID is
`sha256:32a962c62c8efbb69878d639cb94a463945d39b85a8b2ec1e78de49b94841288`,
inspect size 57,630,701 bytes, and default user `decepticon` (UID 10001).
An isolated container connected to disposable loopback Neo4j 5.26.28 and a
local HTTP model test fixture through the production OpenAI-compatible route.
`/ok` and `/assistants/search` returned HTTP 200; the latter listed 21
assistants. Analyst `/runs/wait` returned four messages, including a
`kg_record` call requested by the model, its tool result, and a final model
answer. The tool result reported one created node and zero edges. A direct
database read found one Host with the synthetic key under the selected
engagement, `created_by=analyst`, and the model's tool-call ID as its source
episode. Contract Auditor and AD Operator also executed `kg_record` through
their API graphs. Recon returned a plain answer with no KG tool registered.
The model endpoint captured each role's tool inventory and the follow-up
request containing the tool result. No target scan or real provider call was
made. The run supplied both `engagement_name` and matching `kg_engagement`;
the earlier attempt with only `kg_engagement` returned the expected
`kg_engagement is not set on agent state` tool error.

Without an OpenShell resolver configured, the image correctly omitted
`kg_ingest` from the model tool inventory. At that stage, a live admitted
transfer larger than six MiB was still required.

## Native OpenShell integration and large artifact measurement (2026-12-13)

Merged current main `89716805735cc784adbefa69a18a1d4c5486b850` into
the #1300 task branch without rewriting its history. The merge resolved only
`CHAGELOG.md`, preserving the proposed KG entry and the merged OpenShell
entry. The combined source passed the locked serial all-targets Rust suite:
415 library cases with no failures, plus the binary and integration targets.
The new opt-in live tests were run separately after that suite.
After both live tests were added, all-targets Clippy passed with
`-D warnings` on the combined source.

The current-source `containers/sandbox.Dockerfile` built through the shared
slot with a cache-backed zstd image export. Local image
`decepticon-sandbox-pr1300:local` has ID
`sha256:1f7dd8f7b4238652e756e318844846eeabf115e6914828a5e8fd9c363fbd5046`
and inspect size 1,306,215,535 bytes. Against the isolated official
OpenShell v0.1.12 Docker gateway, the opt-in Rust test provisioned an admitted
current-image sandbox, wrote a 7 MiB file inside it, downloaded it through
the real Rust transport and Python workload bridge, checked every byte, and
deleted that sandbox. It passed **1/1 in 10.68 seconds**. The base64 payload
of 7 MiB is about 9.33 MiB, above the ordinary 8 MiB route ceiling.

The second opt-in test wrote a valid Nmap XML document padded past 7 MiB in
a new admitted sandbox. The real `kg_ingest` path listed and downloaded it
through OpenShell, parsed its Host observation and passed one record to a
trusted recording writer with the correct engagement, role and episode.
It passed **1/1 in 9.13 seconds** and deleted its sandbox. This tests the
transport, bridge, path scope and parser together. The earlier live Neo4j
test covers the database writer separately. A current-source Rust API image
with both Neo4j and OpenShell configured, a real provider-mediated CLI/TUI
flow and the v3.0.0 release gate remain separate measurements.

The current-source Rust API release image then built through the shared slot
in 16 minutes 13 seconds. `decepticon-quantum-kg-slot-final:local` has image ID
`sha256:a3a805d55acdeec0063ed2771c9955ea09e8c732f20cbc70a36ea46f050618f4`,
inspect size 57,169,658 bytes, and ran healthy as UID 10001. In an isolated
host-network container using a disposable model key, the existing local
HTTP model fixture, OpenShell v0.1.12 gateway and Neo4j 5.26.28, `GET /ok`
returned HTTP 200 and `/assistants/search` returned 21 assistants. Analyst
`POST /runs/wait` returned HTTP 200 with a model-requested `kg_record` call,
one tool result and a final answer. Both model requests exposed `kg_record`
and `kg_ingest` among 30 tools; the second saw the tool result. A direct
Neo4j read found exactly one Host for the disposable engagement and key,
with `created_by=analyst` and the model's tool-call ID as its episode. The
ignored live Neo4j record-and-hydrate test also passed **1/1 in 3.67 seconds**
on this combined source. The model fixture is test-only; production uses the
configured OpenAI-compatible model endpoint. This API run called `kg_record`,
while the separate admitted OpenShell test above called `kg_ingest` directly.
An API model-requested `kg_ingest` turn and a real provider-mediated CLI/TUI
flow remain outside this PR's measured scope.
