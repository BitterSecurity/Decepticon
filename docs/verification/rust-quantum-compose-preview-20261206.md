# Rust Quantum Compose preview, 2026-12-06

The optional `docker-compose.quantum.yml` substitutes the Rust Quantum Agent
server for the `langgraph` service and its Rust time-window resumer for the
Python sidecar. The default `docker-compose.yml` remains the installed Python
stack. This is an integration path for local measurements, not the v3.0.0
cutover.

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
The base Compose service also passes its existing `.env` entries and legacy
proxy-key environment variable into the container. The server container checks
that the secret is readable and,
when mounted, that `/var/run/decepticon-ops.sock` is a readable and writable
Unix socket before starting. It rejects UID 0. The explicit UID/GID avoids
running as root and lets a Linux
host user read a mode-0600 socket owned by that account. The launcher still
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
thread and checkpoint behavior still needs a create, restart, and resume test
against the final image.

## Local evidence

- `docker compose -f docker-compose.yml -f docker-compose.quantum.yml --env-file .env config --quiet` passed with a temporary copy of `.env.example`, explicit host UID/GID and a listed model alias. The temporary file was removed. The rendered service used `containers/quantum-agent.Dockerfile`, the Rust server and resumer commands, a single shell command argument, and a file secret sourced from `LITELLM_MASTER_KEY`.
- With the shell variable `LITELLM_MASTER_KEY` unset and a throwaway Compose `.env`, a Debian container running as UID 10001 read the expected test key from `/run/secrets/model_key`. No key value was logged. The throwaway container and network were removed.
- A pre-existing local image `quantum-decepticon-registry-smoke:20261206` ran through the preview overlay as UID 1000 with a Compose secret and required model settings. `docker compose up -d --no-build --wait langgraph` reported `running healthy` after the Rust `/ok` healthcheck. The container and network were removed. No model completion was requested in this smoke check.
- The updated overlay parses with the dedicated PostgreSQL service, private
  network, named volume, health dependency, and single-instance Quantum API
  environment. No PostgreSQL container was started for this change.
- After merging `main` at `a7c18310caa5347fd0df6d7e66bf1fe64dd6fb4b`,
  a fresh synthetic `.env` and UID/GID `1000:1000` passed `docker compose
  config --quiet`. The rendered JSON retained one server shell command,
  model alias `auth/gpt-6-luna`, `QUANTUM_AGENT_CLUSTER=false`, the dedicated
  database and volume, `service_healthy` dependency, Rust resumer entrypoint,
  and the `LITELLM_MASTER_KEY` environment-backed secret. The synthetic
  `.env` was removed. This is configuration evidence only; no model or
  PostgreSQL request ran in this check.

An actual provider-backed completion, PostgreSQL checkpoint restart and
resume, OpenShell workload, CLI/TUI session, Docker build from this head,
cross-platform socket mapping, and checkpoint migration remain to be measured
before switching the installed stack. The shared build coordinator refused
new large builds while Windows C: free space was below its 25 GiB threshold;
no gate was bypassed.
