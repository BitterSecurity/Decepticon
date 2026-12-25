# A0 per-container baseline

Status: harness reconstructed. No completed measurement is recorded here.

A0 measures the launcher default boundary. That boundary is Compose profiles
`cli` and `openshell`, and the 11 services in
`benchmark/product_runtime/implementations/python-langgraph.v1.json`. Each
container is measured on its own cgroup. These rows are not added together to
replace the Stage 0 outer-cgroup total in
[product-runtime-baseline.md](product-runtime-baseline.md).

## Command

```bash
python3 benchmark/a0_efficiency/measure.py --self-check
python3 benchmark/a0_efficiency/measure.py --source-root "$PWD" --preflight --image-tag dev
python3 benchmark/a0_efficiency/measure.py --source-root "$PWD" --output /tmp/a0-run --image-tag dev --stabilize-seconds 30 --idle-seconds 60
```

The measurement command does not build or pull images. `--image-tag dev` selects
the Compose `:dev` references. Project name is `decepticon-a0`.

## Boundary

1. Start with `compose up --profile cli --profile openshell --no-build --wait`.
2. From the CLI container, run `clients/launcher/internal/compose/cli_readiness.js`.
3. Require `/ok` and `graph_id=decepticon`.
4. Wait 30 seconds, then sample 60 seconds of idle.
5. Read cgroup v2 `memory.current`, `memory.peak`, and `cpu.stat` `usage_usec`.
6. On this cgroupfs Docker host, the owned path is `/sys/fs/cgroup/docker/<full-id>`.
7. Render the OpenShell gateway TOML with `allow_unauthenticated_users=true`, the
   same loopback opt-in as the first launcher start.
8. Bind-mount a per-run OpenShell data directory at the same absolute path on
   the host and in the container.
9. Require `openshell-gateway-init` and `openshell-public-web-image` to exit 0.
   Do not take an idle sample from those one-shot services.
10. Keep secret values out of `result.json`. Delete the env file after the run.

If the host cannot read a Docker volume, `tree_bytes` uses a read-only
`alpine:3.20` helper when that image is already present. If `memory.peak` cannot
be written directly, the command retries with `sudo -n`.

## Current result

No `result.json` from a completed run is stored in this repository. A missing
image set is a blocker. Do not treat a partial start as a baseline.

Local checks for the reconstructed command:

```bash
python3 benchmark/a0_efficiency/measure.py --self-check
uv run pytest -q packages/decepticon/tests/unit/benchmark/test_a0_efficiency.py
uv run ruff check benchmark/a0_efficiency packages/decepticon/tests/unit/benchmark/test_a0_efficiency.py
python3 benchmark/a0_efficiency/measure.py --source-root "$PWD" --preflight --image-tag dev
```

On the reconstruction host, `--self-check` passed, the unit tests passed, and
ruff passed. Preflight reported these absent images:
`ghcr.io/bittersecurity/decepticon-litellm:dev`,
`neo4j:5.26.28-community`,
`ghcr.io/bittersecurity/decepticon-sandbox:dev`,
`ghcr.io/bittersecurity/decepticon-langgraph:dev`,
`ghcr.io/bittersecurity/decepticon-cli:dev`,
`quay.io/ai-openshell/gateway:0.1.12`,
`decepticon-public-web:local`,
`ghcr.io/bittersecurity/decepticon-skillogy:dev`.
`postgres:17-alpine` was present. The full measurement command exited 1 and
wrote no `result.json`.
