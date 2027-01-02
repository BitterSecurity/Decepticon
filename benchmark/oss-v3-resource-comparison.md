# OSS v3.0.0 versus v2.2.2: release artifact and runtime benchmark

This is a preliminary, release-artifact comparison. The v3 agent image uses
Rust and Quantum Agent; the v2 agent image uses Python and LangGraph. The
compressed image results below are measured from published `linux/amd64` OCI
manifests. CPU, memory, and request latency have **not** been measured for both
running stacks, so this document makes no performance claim about them.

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

## Runtime comparison still required

Run both published stacks on the same machine with sufficient Docker storage
(or a working overlay driver), identical model and allowed target, and no
other application load. Record at least three runs per version. Measure idle
and active per-container CPU and memory with `docker stats`, total image bytes
with `docker image inspect`, disk use before and after pull with `df` and
`docker system df`, and elapsed time from a submitted TUI prompt to its final
answer. Report median and range, and separately note model latency and network
variance. A throughput or speedup percentage requires these paired runs.

No v2 data migration is included in this fresh-install benchmark.
