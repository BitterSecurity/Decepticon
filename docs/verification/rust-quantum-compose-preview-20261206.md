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
credentials and a non-default `LITELLM_MASTER_KEY`. Select an alias present in
`config/litellm.yaml`, then use the host account that owns the engagement
workspace and OpsControl socket:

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

## Local evidence

- `docker compose -f docker-compose.yml -f docker-compose.quantum.yml --env-file .env config --quiet` passed with a temporary copy of `.env.example`, explicit host UID/GID and a listed model alias. The temporary file was removed. The rendered service used `containers/quantum-agent.Dockerfile`, the Rust server and resumer commands, a single shell command argument, and a file secret sourced from `LITELLM_MASTER_KEY`.
- With the shell variable `LITELLM_MASTER_KEY` unset and a throwaway Compose `.env`, a Debian container running as UID 10001 read the expected test key from `/run/secrets/model_key`. No key value was logged. The throwaway container and network were removed.
- A pre-existing local image `quantum-decepticon-registry-smoke:20261206` ran through the preview overlay as UID 1000 with a Compose secret and required model settings. `docker compose up -d --no-build --wait langgraph` reported `running healthy` after the Rust `/ok` healthcheck. The container and network were removed. No model completion was requested in this smoke check.

The current preview does not configure `DATABASE_URI`, so API checkpoints are
in memory and disappear when its container restarts. An actual provider-backed
completion, OpenShell workload, CLI/TUI session, Docker build from this head,
cross-platform socket mapping, and checkpoint migration remain to be measured
before switching the installed stack. The shared build coordinator refused
new large builds while Windows C: free space was below its 25 GiB threshold;
no gate was bypassed.
