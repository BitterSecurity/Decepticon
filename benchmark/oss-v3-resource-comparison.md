# OSS v3.0.0 versus v2.2.2: release artifact and runtime benchmark

Published v3.0.0 uses Rust and Quantum Agent; v2.2.2 uses Python and
LangGraph. Agent and CLI image transfer sizes decreased. The WSL continuation
below records actual model answers, scoped recon, resource samples and
conversation retention. Runtime observations and their limits are separate
from the portable image-size comparison.

The first sections preserve the earlier Cloud investigation. See
[the WSL continuation](#wsl-public-release-continuation-2027-01-02-utc) for the
subsequent running-stack measurements and
[raw evidence](evidence/oss-v3-wsl-20270102/README.md) for their method.

## Environment and method

- Observation date: 2027-01-01 UTC.
- Fresh Debian 13 Cloud guest, 5 reported CPUs, approximately 17.6 GiB RAM,
  rootless Docker 29.9.2 with the `vfs` storage driver, 32 GB filesystem and
  approximately 30 GB initially available. No source image was built.
- v3 installer: `https://decepticon.red/install`, SHA-256
  `3c504628abe544fa4cb7ad16b20dda9511cd7d70637fe1ad28cbbbe4c87908f1`;
  invoked with `VERSION=3.0.0` and a fresh `DECEPTICON_HOME`.
- Release tag `v3.0.0` resolves to
  `d2623425816afd98e1b57d1af7d80e6bf6562627`. The installed launcher
  reports `Decepticon 3.0.0`; the install directory's `.version` contains
  `3.0.0`.
- GitHub Release `v3.0.0` was publicly published on 2027-01-01 18:32:24 UTC
  (`draft=false`, `prerelease=false`) with release notes and binary, checksum,
  image-digest and SBOM assets. GitHub's `releases/latest` points to `v3.0.0`.
  The public PyPI `decepticon` and `decepticon-core` projects report `3.0.0`.
- All eight public `:3.0.0` OCI index manifests hash to the values in the
  Release's `image-digests.txt`. Their published child manifests, configs and
  layers were readable. Seven indexes contain `linux/amd64` and `linux/arm64`;
  `decepticon-rea` contains only `linux/amd64`, as configured by the release
  build matrix. This validates publication and manifest consistency, not
  runtime startup of every image.
- For each image, `docker buildx imagetools inspect --raw` was used to select
  the `linux/amd64` child manifest and sum `layers[].size`. These are
  compressed transfer bytes, not installed image size or disk use. OCI layers
  can be shared between images; these two pairs are reported independently.

| Component | v2.2.2 image digest | v2 compressed bytes | v3.0.0 image digest | v3 compressed bytes | Change |
| --- | --- | ---: | --- | ---: | ---: |
| Agent (`langgraph` → `quantum-agent`) | `sha256:dfebfd8b01cab108abd66ce83b0ba30c4fbc43d3334b53c3504021f6640811cb` | 148,900,438 | `sha256:14964ead789b0a5e83be4ca3e5dffda698dd97b512235540775123589fc61ef9` | 72,032,260 | 51.62% smaller |
| CLI | `sha256:195745a09473ed57382264841a6f80c52538a4450d58e64cde808e7782a0efa8` | 199,164,566 | `sha256:3ce39a5e555080500b342cf1d5fdbb1b9c684d8831cc5c4c845d0b12875561d3` | 147,096,489 | 26.14% smaller |
| LiteLLM gateway | `sha256:cfe5dc1720d6e957c080cca3e5078b463fa0db8a7e1f76de62918d5caa63b5b9` | 393,537,170 | `sha256:fe111dcdf82352ddafc73cc87e5edf42447d2dd4e1785f8301d739986bc556d7` | 456,799,297 | 16.08% larger |

The digests above come from each release's public `image-digests.txt`. Docker
locally reported matching digests for all six images. On 2027-01-02 UTC, the
published v2.2.2 agent, CLI, and LiteLLM images were pulled to the same daemon.
`docker image inspect .Size` then reported the following uncompressed image
layer totals. These are Docker image sizes, not physical `vfs` disk use; shared
layers and container writable layers make filesystem consumption different.

| Component | v2.2.2 image bytes | v3.0.0 image bytes | Change |
| --- | ---: | ---: | ---: |
| Agent (`langgraph` → `quantum-agent`) | 433,503,195 | 201,701,380 | 53.47% smaller |
| CLI | 589,417,424 | 444,666,895 | 24.56% smaller |
| LiteLLM gateway | 1,222,759,931 | 1,386,100,493 | 13.36% larger |

## Public-install QA observations

The initial fresh-install observations below were rechecked on 2027-01-02 UTC
using the same installed v3.0.0 launcher, configuration, and published images.
The release tag and locally available image digests still matched.

| Check | Observed result |
| --- | --- |
| Installer and launcher | The public script installed v3.0.0 configuration and launcher. It reported success even though its initial `docker compose --profile cli pull` failed because `NEO4J_PASSWORD` was absent before onboarding. The current `main` installer already provides temporary render-only values and fails on an unsuccessful pull; this fix is not part of the immutable v3.0.0 script. |
| Image pull and disk | A subsequent pull with temporary render-only Compose values obtained the v3 agent, CLI, Skillogy and OpenShell gateway images, plus PostgreSQL and Neo4j. The complete pull was interrupted as free space fell near 5 GB while the sandbox and LiteLLM images were still extracting. Docker `vfs` expands layers substantially; the filesystem reached approximately 27 GB used during a standalone LiteLLM pull, which was also stopped before completion. On the resumed QA, the supported launcher again pulled both missing images; free space fell to 3.5 GB before either image was available, so the pull was interrupted. Four unused QA volumes (approximately 589 MB) and an unused Alpine image were then removed, leaving approximately 19 GB free. A guarded pull of only the public LiteLLM v3.0.0 image still fell to 2,042,200,064 free bytes before extraction completed; it was interrupted, and its temporary layers were reclaimed. No local image was rebuilt or substituted. |
| Sequential LiteLLM pull | After removing all other QA images, the filesystem had approximately 30 GB free. The public `decepticon-litellm:3.0.0` image then pulled successfully with digest `sha256:fe111dcdf82352ddafc73cc87e5edf42447d2dd4e1785f8301d739986bc556d7`, matching the Release. Docker reported image size 1,386,100,493 bytes, yet only 1,692,618,752 filesystem bytes remained on the 32 GB root after extraction. This is a filesystem observation with rootless `vfs`, not the image's portable installed size. The remaining images could not safely be pulled alongside it. |
| Sequential v2 LiteLLM comparison | After deleting v3 and rechecking the public v2.2.2 agent and CLI sizes, those images were removed too. The public v2.2.2 LiteLLM image pulled alone from approximately 30 GB free, with its Release digest `sha256:cfe5dc1720d6e957c080cca3e5078b463fa0db8a7e1f76de62918d5caa63b5b9`. Docker reported 1,222,759,931 image bytes; 5,940,707,328 filesystem bytes remained after extraction. Both LiteLLM versions therefore expand greatly on this rootless `vfs` host. |
| Model connection | `codex login status` reported a ChatGPT login. A local `.env` with generated installation secrets and `openai_oauth` was created for QA. `decepticon doctor --json` reported configuration and authentication presence, explicitly without testing provider login validity. No model answer was observed. |
| Service status and diagnostics | `decepticon status --json` returned `[]`. `decepticon doctor --json` failed its required runtime health check because `http://127.0.0.1:2024/ok` refused the connection. `decepticon kg-health` reported both the Quantum endpoint and Neo4j unavailable. After the resumed start attempt, `doctor` also reported a healthy opscontrol daemon, but the agent remained unavailable. |
| Partial Compose probe | Using only already-pulled published images, PostgreSQL and Neo4j started and PostgreSQL became healthy. A direct `docker compose up --no-deps langgraph` refused to create the agent container because the host's trusted approval bind path was absent. This direct path skips engagement preparation and is not a supported full-stack startup test. The partial DB containers were stopped and removed without removing their volumes before the supported launcher attempt. |
| CLI commands | `decepticon --version` and `decepticon version` returned `Decepticon 3.0.0`; `--help`, `onboard --help`, `mcp --help`, `logs --help`, `stop --help`, `status --json`, `doctor --json`, `kg-health`, and `engagements` were invoked. At the initial check, `decepticon stop` exited 0 and the subsequent `status --json` returned `[]`; no services had yet started. Help output is not a functional service test. |
| Removed web command | The installed v3.0.0 launcher does not list `web` in its commands. `decepticon web` exited 1 with `unknown command "web"`; the v3.0.0 TUI source command list has no `/web`. The earlier v2.2.2 web dashboard is not offered by this release. |
| MCP through the installed launcher | A JSON-RPC `initialize` request piped to `decepticon mcp serve` exited with status 1 before a response: `service "langgraph" is not running`. The supported end-to-end path did not initialize. |
| MCP executable in the published Quantum image | Launched `decepticon-mcp --transport stdio` directly from the pulled v3.0.0 Quantum image. JSON-RPC `initialize` returned protocol `2025-03-26` and server info `decepticon` version `0.0.0`; `tools/list` returned 21 tools. A read-only `decepticon_list_graphs` tool call returned `isError: true` because `POST /assistants/search` could not reach `http://127.0.0.1:2024`. This tests the image's MCP protocol path, not the installed launcher's running-service path. |
| Scope and start | The supported `decepticon start --no-update` flow created a one-day `qa-decepticon-red-v3` engagement with exactly one in-scope entry, `decepticon.red`. Automatically suggested subdomains and `*.decepticon.red` were deselected. Passive CT suggestions reported unavailable. The launcher reached `[4/5] Services`, then began pulling the missing LiteLLM and sandbox images; it was interrupted at 3.5 GB free to avoid exhausting the guest. |
| Stop and engagement state | `decepticon stop` exited 0; `status --json` returned `[]`. The trusted `roe.json` remained on disk and `decepticon engagements` listed `qa-decepticon-red-v3` as `red approved`. No conversation had been created to test transcript retention. |
| TUI answer, active scoped recon, restart and conversation retention | Not verified. The full published stack did not start on this `vfs`/32 GB guest, so no model answer, active recon, resumed conversation, or measured service restart was observed. No pass is claimed. |

The terminal provided by this guest defaults to `TERM=dumb`. In that mode,
selecting only ChatGPT OAuth in the accessible onboarding form still led to
prompts for Claude and Anthropic credentials. This was observed twice. The
normal terminal mode was not completed, and the QA `.env` was generated
manually from the release's `.env.example` to continue read-only diagnostics.

The LiteLLM image itself is large, but its registry transfer is far smaller
than the observed `vfs` filesystem increase. The public `linux/amd64` OCI
manifest contains 35 layers totaling 456,799,297 compressed bytes in v3.0.0,
versus 32 layers totaling 393,537,170 compressed bytes in v2.2.2. The largest
base layers are shared between these versions. The primary added v3 layer is
63,308,151 compressed bytes from the Prisma binary relocation step in
`containers/litellm.Dockerfile`. Both versions build on the large upstream
LiteLLM v1.88.1 runtime; their first 17 layer digests are identical. The
approximately 28 GB host filesystem increase
while pulling v3 LiteLLM alone is therefore a rootless `vfs` extraction and
layer-storage effect, not a 28 GB registry artifact or an agent-runtime size.

On a further environment check, unprivileged native OverlayFS mounting returned
`permission denied`. With `/dev/fuse` present, a checksum-verified
`fuse-overlayfs` v1.18 binary failed both a user-namespace mount and a direct
user mount with `Operation not permitted`. The managed daemon remained on
`vfs`; a different storage driver was not available in
this guest. This is an environment constraint, not evidence that the published
v3 images failed on a supported overlay-backed Docker host.

## Cloud runtime comparison limitation

The Cloud guest could not run both full stacks. Its image and filesystem
observations do not establish CPU, memory or response-time improvements.
The following WSL measurements continue that work without changing the public
release artifacts. No v2 data migration is included.

## WSL public-release continuation (2027-01-02 UTC)

The sequential WSL run used public v3.0.0 first, stopped it and removed its six
release image references, then installed public v2.2.2 into a fresh home and
Compose project. No source build, patched image, tag update or release-asset
write was used. The v3 tag still peeled to
`d2623425816afd98e1b57d1af7d80e6bf6562627`. Both launchers and downloaded
configuration passed the public installer's checksum checks and reported the
requested version. Release image digests are in the accompanying evidence.

### Environment and measurement boundary

Ubuntu 24.04.2, WSL2 Linux 6.18.58.1, 18 reported CPUs, Docker-visible memory
12,541,276,160 bytes; Docker 29.6.1, `overlayfs`, containerd snapshotter.
Initially the guest had about 729 GiB free, while Windows C: containing its
VHDX had about 20 GiB free. These are different capacity limits. The public
installer SHA-256 remained
`3c504628abe544fa4cb7ad16b20dda9511cd7d70637fe1ad28cbbbe4c87908f1`.

This was a shared WSL host, not a dedicated benchmark machine. With explicit
operator authorization, 106 old Decepticon containers and their identified
obsolete resources were removed before active sampling; unrelated resources
and source work were preserved. The cleanup receipt records 305 operations
and zero failures. Both versions use fresh separate DB volumes, ChatGPT OAuth,
`eco`, English, and exactly `decepticon.red` as authorized scope. No v2 data
migration was attempted.

`docker stats --no-stream` was sampled 30 times during v3 recon/reporting and
15 times after the interrupted run became idle. CPU is Docker's percentage of
one core (100% = one core), not host-normalized percentage. Memory is Docker's
displayed working-set value in MiB, not a language heap or raw process RSS.
Collection plus a two-second pause produced roughly 4.6-second intervals.
The stack total includes all running QA containers, including the interactive
CLI and dynamic OpenShell sandbox/supervisor. Samples are correlated points
within one session, not 30 independent recon trials.

After the initial question and recon, five arithmetic prompts in a fresh TUI
thread measure Enter dispatch to a
terminal snapshot containing the correct unique answer, with nominal
0.5-second polling. This includes model/network latency and UI rendering.
All five v3 answers were correct and used the `auth/gpt-6-astra` route.
Completed turns also displayed that served model. This is not
an isolated Rust engine throughput test. Versions run sequentially as requested,
not interleaved; host and provider drift remain uncontrolled.

### v3 observed runtime measurements

| Metric | Median | Observed range | Samples |
| --- | ---: | ---: | ---: |
| Agent CPU during bounded recon/reporting | 14.01% | 5.01–138.82% | 30 |
| Agent memory during bounded recon/reporting | 129.6 MiB | 115.3–138.3 MiB | 30 |
| Stack CPU during bounded recon/reporting | 116.62% | 19.46–827.94% | 30 |
| Stack memory during bounded recon/reporting | 2,563.39 MiB | 2,527.43–2,576.94 MiB | 30 |
| Agent CPU after interruption, idle | 9.59% | 4.56–49.79% | 15 |
| Agent memory after interruption, idle | 177.5 MiB | 176.6–178.7 MiB | 15 |
| Stack CPU after interruption, idle | 41.77% | 8.61–168.36% | 15 |
| Stack memory after interruption, idle | 2,513.42 MiB | 2,508.40–2,518.42 MiB | 15 |
| Rendered arithmetic answer | 3.105 s | 2.575–4.135 s | 5/5 correct |

The active window was 03:43:34.535–03:45:49.213 UTC; actual DNS/HEAD ran at
03:43:46–47. Later samples include reporting and an unsuccessful finalization
loop. The idle window was 03:48:32.797–03:49:36.221 UTC. Background assistant
configuration retries were present in both windows. Their CPU cost was not
isolated. These observations do not establish a v2-to-v3 runtime improvement.

### v3 functional evidence and trace findings

| Check | Actual outcome |
| --- | --- |
| Model and TUI | Answered `17 + 25` with `42` and the requested marker; five further arithmetic answers were correct. ChatGPT OAuth served `auth/gpt-6-astra`. |
| CLI and service diagnostics | Supported startup reached the TUI. `status --json` returned nine services; `doctor --json` reported required checks and opscontrol healthy; optional Blue checks were false. `kg-health` verified both runtime and authenticated Neo4j `RETURN 1`. Help, version and engagement commands were also exercised. |
| MCP through installed launcher | Protocol `2025-03-26` initialized, 21 tools listed, and `decepticon_list_graphs` successfully returned 22 assistants. |
| Actual bounded recon | Sandbox DNS returned policy address `198.18.0.2`, no AAAA; supervisor mapping showed `104.21.76.241` and `172.67.202.79`. One HTTPS HEAD to `https://decepticon.red/` returned HTTP 200, curl exit 0. Supervisor audit recorded one allowed HEAD, request sequence 1. No wildcard/subdomain scope or port scan was authorized. |
| Recon natural completion | **Failed.** Both bounded objectives completed, but default `red-team@2` requires a verified-high finding and could not truthfully finalize this connectivity-only task. The model repeated rejected finalization calls, tried a runtime-only operator-stop disposition and attempted to rewrite completed objectives. An artifact-inspection call also initially lacked its required UUID. The operator interrupted at 03:48:04.235, 466.514 s after run creation; this is not a successful recon response-time sample. |
| Stop, restart and retention | Supported stop exited 0 and stopped the stack. Restart resumed the benchmark thread in 109.198 s including scripted engagement selection (one observation). The prior five prompts remained visible and the model recalled `QA-PERSIST-3`. All 82 message IDs from the interrupted recon thread were unchanged after restart. |
| Pre-onboard installer | Still printed success after its initial pull failed on unset installation passwords. Supported onboarding and startup subsequently worked. The already-fixed main installer was not substituted into the measurement. |
| Background agent retry | The seed task PATCHes active system assistants, which the framework deliberately rejects with HTTP 409. It retries every 200 ms and stops each pass at the first assistant, so later graph limits are never seeded. This is a contract mismatch, not a transient readiness problem. |

The recon termination problem and seed retry are separate findings; neither is
proven to cause the other's latency. Existing `red-team@1` source/catalog support
was identified but not used to turn the failed default-workflow observation into
a pass. A durable seed fix needs defaults registered before serving; stopping
409 retries alone would leave required limits unapplied. A dependency update
also intersects the persisted Work identity prerequisite tracked in #2044.
No unsafe pin update or migration was attempted for this benchmark.

### WSL storage interpretation

The containerd store's `.Size` differs from the older Cloud store: v3 agent
inspection returned 72,040,045 bytes and LiteLLM 456,821,318 bytes, while image
listing showed about 290 MB and 1.95 GB of disk usage. Do not compare those
inspection values with the Cloud uncompressed-image table as the same metric.
Use the platform-specific OCI layer totals above for portable transfer sizes.

Allocated Docker-store blocks were observed during/after v3 pulling, but those
snapshots included old resources and were followed by cleanup. v2 images were
already partially cached. Guest `df`, shared layers, pre-existing volumes,
concurrent host activity and VHDX allocation therefore do not provide a matched
per-version installation footprint. Actual disk snapshots are retained as
observations; **no physical-disk savings percentage is claimed**.

### v2 sequential runtime comparison

The public installer installed launcher/configuration 2.2.2 successfully.
All five default Decepticon images matched release digests. The optional web,
REA and Sliver images were not runtime-tested. Separate fresh DB volumes and
project `publicqa2` were used after v3 stopped and its images were removed.
Normal-terminal onboarding selected ChatGPT OAuth, eco and English; optional
LangSmith and telemetry were declined. The default seven-day v2 engagement
window differs from v3's one-day window, but both contain only `decepticon.red`.

The entire default stack reached healthy status and the actual TUI answered
`42 QA-V2-WSL-42`, served by `auth/gpt-6-astra`. Installed-launcher MCP initialized,
listed 21 tools and returned 21 assistants through `decepticon_list_graphs`.
`doctor --json` reported required checks and opscontrol healthy. `kg-health`
reported Neo4j `ok: true`; the fresh empty graph emitted missing-property
notifications. These were successful diagnostics, not a model-provider login
check by `doctor` itself.

The identical recon prompt executed DNS at 04:09:13.846–04:09:14.382 UTC and one
HTTPS HEAD at 04:09:14.685–04:09:15.337 UTC. DNS returned A records
`172.67.202.79`, `104.21.76.241` and AAAA records
`2606:4700:3030::ac43:ca4f`, `2606:4700:3033::6815:4cf1`.
HEAD returned HTTP/2 103 early hints followed by 200, exit 0, no redirect.
v3's synthetic IPv4/no-AAAA answer is its policy DNS view, not evidence that
the public domain lost IPv6 between runs. Neither probe followed response links.

v2 also failed to close this bounded task naturally. It corrected an initially
invalid OPPLAN creation and unpinned report references, then tried rejected
operator-stop, search-exhausted and blocked dispositions. It began adding a new
objective after the authorized connectivity objectives were complete. The
operator interrupted the run at 04:11:46.149 UTC, 250.722 s after creation.
This is not a successful end-to-end recon latency. The closure mismatch is
observed in both public versions, not established as a new Rust regression.

Resource observations below compare different phases of the same requested task.
The v2 active window includes planning, network work and early reporting; v3
sampling began later and includes the finalization loop. They are not equivalent
completed-work windows, so no active-CPU speedup is calculated. Both post-recon
idle windows follow an operator interruption.

| Metric | v2.2.2 median (range) | v3.0.0 median (range) | Samples per version |
| --- | ---: | ---: | ---: |
| Agent CPU, active | 83.72% (44.68–195.44) | 14.01% (5.01–138.82) | 30 |
| Agent memory, active | 553.40 MiB (551.50–564.50) | 129.60 MiB (115.30–138.30) | 30 |
| Stack CPU, active | 302.29% (68.94–1089.28) | 116.62% (19.46–827.94) | 30 |
| Stack memory, active | 3158.71 MiB (3093.44–3300.16) | 2563.39 MiB (2527.43–2576.94) | 30 |
| Agent CPU, idle | 79.70% (43.58–193.62) | 9.59% (4.56–49.79) | 15 |
| Agent memory, idle | 546.90 MiB (541.70–557.10) | 177.50 MiB (176.60–178.70) | 15 |
| Stack CPU, idle | 165.10% (74.95–300.67) | 41.77% (8.61–168.36) | 15 |
| Stack memory, idle | 3283.46 MiB (3249.16–3324.50) | 2513.42 MiB (2508.40–2518.42) | 15 |

- v2 active samples: `2027-01-02T04:07:36.219174+00:00` to `2027-01-02T04:09:57.206244+00:00`.
- v2 idle samples: `2027-01-02T04:11:47.775581+00:00` to `2027-01-02T04:12:57.473889+00:00`.
- v3 active samples: `2027-01-02T03:43:34.534658+00:00` to `2027-01-02T03:45:49.213380+00:00`.
- v3 idle samples: `2027-01-02T03:48:32.797372+00:00` to `2027-01-02T03:49:36.220526+00:00`.

### Arithmetic response time

| Public version | Median | Range | Correct answers |
| --- | ---: | ---: | ---: |
| 2.2.2 | 3.560 s | 3.117–5.229 s | 5/5 |
| 3.0.0 | 3.105 s | 2.575–4.135 s | 5/5 |

The ranges overlap, and the median gap is smaller than observed variation.
**No demonstrated answer-speed improvement** is claimed. All five prompts used
the same numbers, model route and Enter-to-first-correct-answer boundary.
Neither version made model-selected tool calls for these arithmetic prompts.
Internal middleware preparation is part of the shipped application path.

### Restart retention and matched idle follow-up

v2 stopped successfully and resumed its benchmark conversation after 281.455 s,
including scripted engagement selection. Its 12 saved message IDs were identical
before and after restart, and the model recalled `QA-PERSIST-2`. This is one
startup observation, not a repeated startup-speed comparison with v3's 109.198 s.

To remove the different recon histories from the memory comparison, the follow-up
uses a six-turn arithmetic/marker transcript, a full stop/start, one correct marker
recall and a 30-second settling period before 15 Docker-stat samples. Both versions
use the same five arithmetic questions and marker instruction. No recon runs
remain active during this follow-up. The measured service is the agent container;
its value is not a whole-stack or pure language-runtime footprint. The Compose
service name remains `langgraph` for compatibility, but the v3 container uses
the verified `decepticon-quantum-agent:3.0.0` image.

After v2's final stop, the six public v3 images were restored and their release
digests reverified. One initial pull failed because the WSL DNS resolver timed
out resolving `ghcr.io`; resolution recovered without a resolver/configuration
change. The subsequent supported start restored the stack. That 247.383-second
start included image pulling and is excluded from startup comparison.

### Matched post-resume results

The 12 pre-restart messages have identical roles and contents after normalizing
only the version marker. Both versions restored the same 12 message IDs within
their own thread and then correctly recalled the marker.

| Agent metric | v2.2.2 median (range) | v3.0.0 median (range) | Samples per version |
| --- | ---: | ---: | ---: |
| Working-set memory | 508.60 MiB (507.40–509.50) | 59.60 MiB (58.98–64.45) | 15 |
| CPU, one-core scale | 42.94% (26.55–93.08) | 5.02% (3.38–12.09) | 15 |

Agent working-set memory was **88.28% lower** in this matched post-resume
observation. The ranges did not overlap. These are 15 correlated samples from
one restart per version, not 15 independent trials. The result compares the
public products as shipped, including their runtime configuration; it does not
separate the effects of Rust, Quantum Agent, dependencies and application code.
No whole-stack, throughput or CPU-speedup claim is inferred from this row.
Background services/retry activity remain included even with no active user run.

Both public versions' images, separate configuration and DB volumes remain
available locally; only the v3 stack is left running. Public tags and release
assets were not changed. Source fixes and predefined-workflow improvements are
separate follow-up work.

### Active question CPU and memory follow-up

Both public versions completed the same ten arithmetic questions correctly through
the TUI, with `auth/gpt-6-astra` reported for every turn. Each version used a fresh
transcript after an untimed provider warmup. These are ten sequential turns in one
process session per version, measured v3 first and v2 second on the shared WSL host.
They are not ten independent process trials or an interleaved benchmark.

The measurement window starts before Enter dispatch and ends after the unique
correct answer and the ready footer are visible. Read-only cgroup v2 counters
provide CPU time from the change in `cpu.stat` `usage_usec`. CPU seconds count
actual container CPU consumption across cores, including background tasks.
Mean CPU percentage divides that consumption by elapsed time on a one-core scale.
It therefore also depends on provider waiting time. Neither metric isolates
request-specific CPU or the Rust language implementation.

Working-set memory is `memory.current - inactive_file`, sampled at nominal
250 ms intervals. This follows the Linux cgroup v2 cache subtraction documented
by [Docker stats](https://docs.docker.com/reference/cli/docker/container/stats/).
Actual sample timestamps are retained. Sampled peaks can miss shorter spikes.
The table aggregates per-turn measurements, rather than pooling samples from
long and short requests. LiteLLM, databases and other containers are excluded.

| Agent metric | v2.2.2 median (min to max) | v3.0.0 median (min to max) |
| --- | ---: | ---: |
| CPU time per completed question | 1.922 CPU-s (1.164 to 3.702) | 0.320 CPU-s (0.187 to 1.017) |
| Mean CPU usage during a question | 47.15 % (28.32 to 63.25) | 9.04 % (7.06 to 28.50) |
| Median working-set memory within a question | 559.27 MiB (558.72 to 559.71) | 66.12 MiB (63.86 to 68.92) |
| Sampled peak working-set memory within a question | 561.15 MiB (558.81 to 571.93) | 66.74 MiB (64.32 to 74.65) |
| Enter to correct answer and ready state | 4.120 s (3.594 to 5.886) | 3.341 s (2.560 to 4.932) |

All 10/10 measured turns succeeded per version. v2 has 198 raw samples and v3
has 151. In this observation, median CPU consumption per completed question was
83.37% lower and median sampled peak memory was 88.11% lower in v3. The observed
ranges did not overlap. These are question-processing resource observations,
not a general speedup, recon benchmark, throughput result or whole-stack saving.
The sequential order, shared host, provider waits and background runtime work
limit causal interpretation. No profiling isolated the contribution of Rust or
Quantum Agent, and repeated interleaved sessions have not established robustness.
The elapsed-time row is retained as context, not an advertised response-speed gain.

An initial v3 warmup failed with HTTP 401 before any measured turn. The host's
auth file had been replaced while the existing LiteLLM container retained the
older bind-mounted inode. Restarting that container refreshed the mounted file;
a new unique warmup and all measured requests then succeeded. This was a runtime
credential reload, not a source fix. No credential values are included in evidence.

Reproduce summaries with `summarize-active-turns.py v2-active-turns.json` and the
corresponding v3 input. The raw counters, TUI completion snapshots and measurement
script are retained alongside the other evidence. Both saved transcripts contain
20 expected messages and zero model-selected tool calls. The verification receipt
is `active-turn-verification.json`. After measurement, v2 was stopped and the
public v3 stack was restored successfully.
