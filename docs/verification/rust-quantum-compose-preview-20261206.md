# Rust Quantum Compose preview, 2026-12-06

The optional `docker-compose.quantum.yml` substitutes the Rust Quantum Agent
server for the `langgraph` service and its Rust time-window resumer for the
Python sidecar. The default `docker-compose.yml` remains the installed Python
stack. This is an integration path for local measurements, not the v3.0.0
cutover.

The overlay forwards `DECEPTICON_BROWSER_PROVIDER` to the Rust server using
the base service's `obscura` default and preserving an explicit `none`. The
browser tool implementation is still on a separate unmerged branch, so this
Compose check establishes environment forwarding, not a working browser flow.

The overlay also passes the existing `neo4j` service's Bolt URL, user, and
password to the Rust server, retains only the management `decepticon-net`
network, and waits for Neo4j health. This is needed by the Rust OSINT `kg_*`
tools being ported separately. The rendered configuration alone does not
prove a live KG tool call, and the new environment variables have not been
validated with a rebuilt Rust image.

## Real model configuration

The Rust server constructs `ChatOpenAi` during startup. It requires a LiteLLM
model alias and reads the LiteLLM master key from a file secret. Its model
override and fallback middleware clone that same proxy and key-file setup.
`GenericFakeChatModel` is confined to Rust `#[cfg(test)]` modules or the
separate test source files.

In a local checkout, prepare an ignored `.env` with working LiteLLM provider
credentials, a non-default `LITELLM_MASTER_KEY`, and a non-default
`POSTGRES_PASSWORD` containing only URI-safe characters. Select an alias from
`config/litellm.yaml` or one registered by an enabled subscription route. Use
the host account that owns the engagement workspace and OpsControl socket:

```sh
export DECEPTICON_QUANTUM_UID="$(id -u)"
export DECEPTICON_QUANTUM_GID="$(id -g)"
export DECEPTICON_QUANTUM_MODEL=anthropic/claude-sonnet-4-6
docker compose -f docker-compose.yml -f docker-compose.quantum.yml \
  --env-file .env build langgraph
docker compose -f docker-compose.yml -f docker-compose.quantum.yml \
  --env-file .env up -d --wait langgraph time-window-resumer
docker compose -f docker-compose.yml -f docker-compose.quantum.yml \
  --env-file .env --profile cli run --rm cli
```

For a Codex login instead of an Anthropic API key, set
`DECEPTICON_AUTH_CHATGPT=true` in `.env`, export
`CODEX_AUTH_VOLUME="$HOME/.codex/auth.json"`, and select
`DECEPTICON_QUANTUM_MODEL=auth/gpt-6.1-sol`. The file must contain a valid
login. The base Compose file mounts it into LiteLLM, whose startup registers
the `auth/gpt-6.1-sol` route when that flag is enabled. This route has not yet
completed a live Rust agent run in this preview.

Stop the preview with both Compose files so its dedicated database service is
included. This retains the checkpoint volume:

```sh
docker compose -f docker-compose.yml -f docker-compose.quantum.yml \
  --env-file .env down
```

The default launcher's `stop` and `remove` commands do not include this
optional overlay. Do not use `down --volumes` if you need the preview's
checkpoints.

The preview uses the existing LiteLLM service at `http://litellm:4000/v1`.
Compose sources the key from `.env` and mounts it at
`/run/secrets/decepticon_litellm_key`; the Rust model reads that file path.
The overlay replaces the inherited Python service's environment, `env_file`,
mounts, networks, and dependencies using Compose `!override`. Provider keys
and the LiteLLM master key are absent from the Rust server environment; the
model key is available through the file secret only. This overlay requires a
Docker Compose implementation that supports `!override` (tested with v5.3.1).
The server checks that the secret is readable and, when mounted, that
`/var/run/decepticon-ops.sock` is a readable and writable Unix socket before
starting. It rejects UID 0. The explicit UID/GID lets a Linux host user read
a mode-0600 socket owned by that account. The launcher still
uses the Python stack by default; its generated OpsControl overlay mounts into
the same `langgraph` service name if included in a manual Compose file chain.
Windows and macOS socket ownership behavior has not been measured for this
preview.

## Local checkpoint storage

The overlay adds a dedicated `quantum-postgres` service and the
`quantum_postgres_data` named volume. The Rust API receives `DATABASE_URI`,
selecting Quantum Agent API's PostgreSQL records, checkpointer, and store.
`QUANTUM_AGENT_CLUSTER=false` disables the cross-instance channel for this
single local API instance, so the preview does not need Redis. The pool is
limited to 10 connections. The database has no published host port.

The Quantum database is separate from LiteLLM's `postgres_data` volume. A
normal Compose restart or `down` retains its named volume; `down --volumes`
deletes it. Existing Python LangGraph checkpoints are not migrated. Durable
thread and checkpoint behavior passed a create, server restart, and subsequent
run test with a locally verified Rust image. The final image from this PR head
has not been built.

## Local evidence

- `docker compose -f docker-compose.yml -f docker-compose.quantum.yml --env-file .env config --quiet` passed with a temporary copy of `.env.example`, explicit host UID/GID and a listed model alias. The temporary file was removed. The rendered service used `containers/quantum-agent.Dockerfile`, the Rust server and resumer commands, a single shell command argument, and a file secret sourced from `LITELLM_MASTER_KEY`.
- With the shell variable `LITELLM_MASTER_KEY` unset and a throwaway Compose `.env`, a Debian container running as UID 10001 read the expected test key from `/run/secrets/model_key`. No key value was logged. The throwaway container and network were removed.
- A pre-existing local image `quantum-decepticon-registry-smoke:20261206` ran through the preview overlay as UID 1000 with a Compose secret and required model settings. `docker compose up -d --no-build --wait langgraph` reported `running healthy` after the Rust `/ok` healthcheck. The container and network were removed. No model completion was requested in this smoke check.
- The updated overlay parses with the dedicated PostgreSQL service, private
  network, named volume, health dependency, and single-instance Quantum API
  environment.
- After merging `main` at `a7c18310caa5347fd0df6d7e66bf1fe64dd6fb4b`,
  a fresh synthetic `.env` and UID/GID `1000:1000` passed `docker compose
  config --quiet`. The rendered JSON retained one server shell command,
  model alias `auth/gpt-6-luna`, `QUANTUM_AGENT_CLUSTER=false`, the dedicated
  database and volume, `service_healthy` dependency, Rust resumer entrypoint,
  and the `LITELLM_MASTER_KEY` environment-backed secret. The synthetic
  `.env` was removed. This was a configuration check before the live run below.
- Rendered Compose v5.3.1 JSON with an ignored local `.env` passed an assertion
  that the Rust server has no inherited `env_file`, provider-key environment
  names, Python credential mounts, `sandbox-net`, or Python `sandbox`/`neo4j`
  dependencies. It has one `/workspace` mount, `decepticon-net`, and only
  `litellm` and `quantum-postgres` health dependencies. The resumer has no
  inherited Python environment and no API-server healthcheck.
- A disposable project `decepticon-quantum-compose1260` started PostgreSQL
  17-alpine and the Rust server as UID:GID 1000:1000, with a pre-existing
  locally verified image `quantum-decepticon-verifier-live:20261207`. The
  database and `/ok` were healthy. Runtime inspection found only `/workspace`
  mounted into the server, no provider-key environment variables, and a
  readable model-key file secret. A test-only Compose override attached the
  server to an already-running local LiteLLM proxy network; the shipped overlay
  still addresses its own `litellm` service.
- A provider-backed `POST /runs/wait` returned HTTP 200 in 2.11 seconds with
  two messages and the final reply `I can respond.` A new thread returned
  HTTP 200 in 1.38 seconds. Its PostgreSQL-backed checkpoint contained two
  messages and ID `1f1f1c21-1938-6af3-8009-dac6bb6b60ea`. After restarting
  the Rust API container, `GET /threads/{id}/state` returned the same checkpoint
  ID and messages. A follow-up provider-backed run returned HTTP 200 in
  1.14 seconds, answered the prior-reply question with `I can respond.`, and
  advanced the state to four messages and checkpoint ID
  `1f1f1c22-17ff-6d82-8014-99bba3a0e17f`.
- The Rust resumer process ran as UID:GID 1000:1000. Its `--list` command
  reached the Rust API and returned `[]`; no time-window interruption was
  created, so automatic resumption remains unmeasured. An inherited API
  healthcheck initially marked the running resumer unhealthy; disabling that
  healthcheck in the overlay fixed the container status.
- After merging `main` at `3022d2c2dfad7deade7fd0ce8f24fb1974d7a92b`,
  `docker compose -f docker-compose.yml -f docker-compose.quantum.yml
  --env-file .env config --quiet` passed with a temporary copy of
  `.env.example`, UID/GID `1000:1000`, and model alias `auth/gpt-6-luna`.
  The temporary `.env` was removed. This checked the updated Compose source;
  it did not rebuild the Rust image or repeat the provider-backed run.
- Docker Compose v5.3.1 rendered the current overlay twice with a temporary,
  ignored copy of `.env.example`, UID/GID `1000:1000`, and synthetic model
  settings. With `DECEPTICON_BROWSER_PROVIDER` unset, the Rust service's
  rendered value was `obscura`; with it set to `none`, the value was `none`.
  Both renderings had no inherited `SANDBOX_URL`, LiteLLM master key in the
  Rust environment, or inherited `env_file`. The temporary `.env` was removed.
  No image, browser, or OpenShell execution was performed for this check.
- After adding Neo4j forwarding, Docker Compose v5.3.1 rendered the overlay
  with synthetic settings. The Rust server received the expected Bolt URL,
  username, and password, remained only on `decepticon-net`, and added a
  `neo4j: service_healthy` dependency alongside LiteLLM and Quantum PostgreSQL.
  This is a Compose configuration check, not a Neo4j tool execution.
- After merging main `77981e7c` into this draft branch, a fresh Compose render
  with synthetic settings again returned `true` for the Neo4j URL/user/password,
  browser-provider default, all three healthy dependencies, management-only
  network, and absent inherited `env_file`. The temporary `.env` was removed.
  This merge brought newer Rust source into the branch; the reused image tests
  above do not validate the merged source or its final image.

An OpenShell workload, time-window interruption/resumption, CLI/TUI session,
Docker build from this head, cross-platform socket mapping, and Python-to-Rust
checkpoint migration remain to be measured before switching the installed
stack. The shared build coordinator refused
new large builds while Windows C: free space was below the then configured
25 GiB threshold; no gate was bypassed.


## Latest main configuration verification (2026-12-08)

A clean verification worktree merged PR #1260 with remote main
`75e3f1ddf7b928fa3d05ddd511999d7600badfc8` without rewriting history.
Only `CHAGELOG.md` conflicted; the proposed preview entry and newer merged
entries were retained. On the combined source, Docker Compose rendered the
base plus Quantum overlay with a disposable `.env` copied from `.env.example`.
The JSON output confirmed UID:GID `1000:1000`, the chosen `zai/glm-5.3`
LiteLLM alias, default browser provider `obscura`, no inherited `env_file`
or master-key environment variable, only the management network, healthy
LiteLLM/Neo4j/Quantum PostgreSQL dependencies, and a disabled resumer
healthcheck. The temporary `.env` and JSON render were removed; the worktree
is clean.

Windows C: free space was 5,312,421,888 bytes after the render, below the
current user-set 5 GiB build admission. This is a configuration measurement
only. A current-source image, real model run, OpenShell workload, time-window
resumption, and CLI/TUI session remain unmeasured.

## Current PR head configuration check (2026-12-08)

The task branch fast-forwarded to its published head `106cdc82`, then merged
`main` `7dc600e21ab1c95def03165ef12342174da5e8f2` as `5872cf57`.
The README conflict preserved both the registered OPPLAN tools and the new
unregistered search session module. Rustfmt, locked offline Cargo metadata,
and diff checks passed on the combined source.

Docker Compose rendered the base and Quantum overlay with a disposable copy
of `.env.example`, UID:GID `1000:1000`, model alias `auth/gpt-6-luna`, and a
placeholder proxy key. Six assertions passed for the non-root server and
resumer, Quantum PostgreSQL dependency, selected model, absence of inherited
Python `env_file`, and absence of the master key from server environment.
The disposable `.env` was removed. This did not build an image or call a model.

Windows C: had about 4.80 GiB free, below the 5 GiB build admission. The
current-head image, real model, OpenShell, time-window resume, CLI/TUI, and
legacy checkpoint migration gates remain open.

## Latest main and build shape (2026-12-13)

This section supersedes the earlier statements that the current-source image,
real model run, and OpenShell workload were pending. Earlier sections preserve
the status measured on their dates.

Branch merge `bc01fb2a` incorporated remote main `d7407409`, including the
dedicated Rust public-web image. The only source conflict was `CHAGELOG.md`:
the proposed preview entry and newer merged entries were both retained, while
the already merged #1323 cache entry was taken from main. Rustfmt and a fresh
Compose v5.3.1 render passed with synthetic model settings and UID:GID
`1000:1000`. The rendered Rust server received the explicit
`DECEPTICON_PUBLIC_WEB_IMAGE` override, selected model alias, and healthy
Quantum PostgreSQL dependency without inheriting the Python `env_file`.

The preview Dockerfile now uses named BuildKit caches for the Cargo registry,
Git checkout, and release target. Only the two installed Rust executables
leave the builder stage. A source change can reuse compiled dependencies
without accumulating a new target tree in every Docker image layer.

The shared build slot completed a Docker Compose build from this merged source
with the preview Dockerfile. The first image
`decepticon-quantum-agent:local` had ID
`sha256:2743618fdbc305388de2fc7779c8590edb3c1b3f38d994380d046966ddd1d8d3`,
an inspect size of 56,835,766 bytes, and default UID 10001. This was a local
build, not a published release image. After adding the Cargo Git cache mount,
a second shared-slot Compose build passed. It produced image
`sha256:00fafa04a0a2e6c29d6a781c40545f87c55d1eeada1fd786d1a11d9fc4cdcd61`,
inspect size 56,835,762 bytes, and default UID 10001. Its server and resumer
binary SHA-256 values were
`f1cf76402f103c28df429b924d31e027aa05b15863f66c7428d0b5b8dace47fd`
and `fb55aaa68fa8e899e148c2bc91ab5d47eaaeafa11560301e79794729543fcb59`.
The real-model checks below used the first image; the only later Dockerfile
change added the Cargo Git cache mount.

An independent verifier ran the second
image as UID:GID 1000:1000 on an isolated Docker network with a dummy key and
mock OpenAI endpoint. `/ok` returned HTTP 200, `/assistants/search` listed
21 assistants, and a benign coordinator `POST /runs/wait` returned HTTP 200
in 0.067 seconds with a human message and `I can respond.` The mock endpoint
received a `POST /v1/chat/completions` and returned HTTP 200. This smoke used
no private provider credentials or OpenShell workload.

The isolated Compose project `decepticon-q1260-live` started the Rust server,
Rust resumer, LiteLLM, PostgreSQL, Neo4j, and OpenShell gateway. The server
and both databases were healthy. The resumer's one-shot `--list` returned
`[]` against that server.
No interrupted time-window thread was present.

With the locally configured `auth/gpt-6.1-sol` LiteLLM route, a benign
stateless `POST /runs/wait` returned HTTP 200 in 2.437 seconds and replied
`I can respond.` A separate `POST /threads/{id}/runs/wait` returned HTTP 200
in 1.748 seconds; `GET /threads/{id}/state` showed two messages and checkpoint
`1f1f6983-8581-6ba8-8009-8237abf6dff1`. After restarting the Rust server,
the same checkpoint and messages remained. A second threaded run returned
HTTP 200 in 1.689 seconds, repeated `I can respond.`, and advanced to four
messages and checkpoint `1f1f6984-a77a-60c0-8014-f83825f67621`. A
`thread_id` placed in a stateless `/runs/wait` body does not select a
persistent thread; the threaded route is required.

The `recon` assistant used `load_skill` and `web_search` in a benign
provider-backed run. The latter returned an `https://www.example.com/` result
for the general query `Example Domain`; the run returned HTTP 200 in 13.59
seconds. The OpenShell public-web workload ran as UID:GID 1000:1000 with the
dedicated `decepticon-public-web:local` image and loaded policy. This measured
general web search without an engagement RoE target on the current Compose
stack. The coordinator itself does not expose `web_search`; it delegates that
tool to specialist assistants such as `recon`.

Two other configured routes did not complete in this environment. The
`openai/gpt-5-nano` attempt reached LiteLLM but returned
`UnsupportedParamsError` because its request included `temperature=0.4` and
the provider requires 1. The configured Anthropic route returned HTTP 401
for its local API key. These failures were not counted as successful model
runs. The GPT-5 parameter compatibility needs a separate runtime fix; the
Anthropic key requires operator configuration.

The preview still does not establish automatic time-window resumption, a
real CLI/TUI session, legacy Python checkpoint migration, cross-platform
socket mapping, or full v3 parity. The installed default remains Python.
