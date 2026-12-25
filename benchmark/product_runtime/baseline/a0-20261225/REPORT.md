# Stage 0 A0 per-container baseline

- Captured at: `2026-12-25T10:05:11Z`
- Source commit: `1565d1de7aa5844543a8c8f08e859342c1b60f6b`
- Branch: `feat/stage0-a0-container-measurement-20261225`
- Product: current Python/LangGraph Compose stack (`cli` + `openshell` profiles)
- Whole-product Stage 0 outer-cgroup path: preserved in `measurement.py` / `ownership.py`

`GOAL.md` is not present in this repository. Stage 0 measurement context was taken from `docs/verification/product-runtime-baseline.md` and `benchmark/product_runtime/`.

## Conditions

Measured on the current product, with no model API keys:

- install/image disk bytes per image (`docker image inspect` `Size` plus layer-hash inventory)
- per-container allocated disk (`docker inspect --size`: `SizeRw`, `SizeRootFs`)
- service startup time to healthy/running, recorded as elapsed seconds from Compose start
- idle RSS (last nested-cgroup `memory.current` after a 30 s stabilize and 60 s idle window)
- idle CPU (`cpu.stat` `usage_usec` delta over the idle window)
- per-container `memory.peak` from container start through idle

Deferred (model-key or representative-task dependent):

- `existing_data_read`: Stage 0 existing-data read uses the live CLI/API path after idle
- `representative_task`: requires a model endpoint or replay fixture plus API credentials
- `interrupt_resume`: requires the representative-task CLI/API workload
- `mcp_resumer_smoke`: requires a started product API and MCP stdio session
- `qualifying_five_trial_baseline`: official Stage 0 baseline includes model-backed replay phases

No provider API keys were added. Install-time secrets were generated ephemerally for Compose interpolation and redacted after the run.

## Environment

- Docker server: `29.1.3`
- Docker Compose: `2.40.3`
- cgroup driver: `cgroupfs`
- cgroup v2: yes
- nested container cgroups: `/sys/fs/cgroup/docker/<container-id>/`
- Host: Cloud Agent Linux VM; Docker was installed in this environment for the measurement
- Product images: locally built from this checkout and tagged `:latest`. The implementation contract still lists `:dev` tags; those tags were missing and are recorded as `missing` in `images.csv`.

## Per-container numbers

Startup is elapsed time from Compose project start to first healthy/running observation. Idle RSS is the last `memory.current` sample. `memory.peak` is the kernel peak from cgroup creation through the idle window.

| Service | Image disk (bytes) | SizeRw (bytes) | Startup (s) | Idle RSS (bytes) | Idle CPU (s) | memory.peak (bytes) | Status |
|---|---:|---:|---:|---:|---:|---:|---|
| postgres | 309785804 | 59 | 6.811 | 72077312 | 0.158 | 76230656 | ready |
| litellm | 1386091164 | 2109 | 32.624 | 644272128 | 0.923 | 1026920448 | ready |
| neo4j | 590157606 | 266144238 | 11.017 | 1007415296 | 0.616 | 1011073024 | ready |
| sandbox | 3515061354 | 1602 | 17.093 | 40349696 | 0.092 | 44208128 | ready |
| langgraph | 423462730 | 0 | 60.219 | 508596224 | 1.128 | 523726848 | ready |
| cli | 591648422 | 0 | 65.140 | 73117696 | 0.050 | 126775296 | ready |
| openshell-gateway-init | 180271439 | 0 | 0.884 | unavailable | unavailable | unavailable | ready (one-shot exit 0) |
| openshell-public-web-image (web) | 99676075 | 0 | 0.884 | unavailable | unavailable | unavailable | ready (one-shot exit 0) |
| openshell-gateway (gateway) | 180271439 | 0 | 12.009 | 55500800 | 0.094 | 55758848 | ready |
| skillogy | 181526397 | 77119 | 60.219 | 161587200 | 0.514 | 172797952 | ready |
| time-window-resumer | 423462730 | 0 | 62.454 | 104734720 | 0.057 | 107708416 | ready |

Parent `/sys/fs/cgroup/docker` aggregate at the startup snapshot: `memory.current=9668009984`, `memory.peak=9679056896`. This parent includes BuildKit and other engine state and is supplementary. Official Stage 0 ownership remains the outer DIND engine scope.

All 11 required services reached ready. LiteLLM restart count was 0. Idle sampling collected 61 samples per long-running container.

## Image inventory

| Reference | Size (bytes) | Status |
|---|---:|---|
| postgres:17-alpine | 309785804 | present |
| neo4j:5.26.28-community | 590157606 | present |
| quay.io/ai-openshell/gateway:0.1.12 | 180271439 | present |
| decepticon-public-web:local | 99676075 | present |
| ghcr.io/bittersecurity/decepticon-litellm:latest | 1386091164 | present |
| ghcr.io/bittersecurity/decepticon-langgraph:latest | 423462730 | present |
| ghcr.io/bittersecurity/decepticon-cli:latest | 591648422 | present |
| ghcr.io/bittersecurity/decepticon-sandbox:latest | 3515061354 | present |
| ghcr.io/bittersecurity/decepticon-skillogy:latest | 181526397 | present |
| ghcr.io/bittersecurity/decepticon-*:dev | 0 | missing |

Layer digests and inspect SHA-256 values are in `image-layer-inventory.json` and `images.json`.

## Limitations

- One-shot services (`openshell-gateway-init`, `openshell-public-web-image`) exited before a nested cgroup snapshot could be taken, so idle RSS/CPU and `memory.peak` are unavailable for those two containers.
- Startup seconds are elapsed from Compose start, including staged waits for earlier services. They are not isolated per-container boot durations.
- This Cloud Agent environment initially had `iptables-legacy` `FORWARD` policy `DROP` while Docker programmed nftables. Inter-container TCP timed out until the legacy `FORWARD` policy was set to `ACCEPT`. The successful capture is `/tmp/a0-20261225-r5`; an earlier attempt aborted during that network failure and is not used as baseline evidence.
- Published GHCR `:latest` LiteLLM was stale relative to the current Dockerfile in an earlier diagnostic start. The recorded numbers use locally built images from this checkout.
- Official whole-product Stage 0 warm-up plus five trials were not re-run. That path still requires the nested DIND driver, launcher, and model/replay credentials.
- GitHub Actions did not run for this branch. Local unit tests were executed instead.

## Commands

```bash
# Local image build from this checkout
sudo -E docker compose -f docker-compose.yml --profile cli --profile openshell \
  build litellm langgraph skillogy cli sandbox openshell-public-web-image

# A0 capture
uv run python -m benchmark.product_runtime container-baseline \
  --source-root "$PWD" \
  --output /tmp/a0-20261225-r5 \
  --idle-seconds 60 \
  --stabilize-seconds 30 \
  --startup-timeout-seconds 600 \
  --version latest \
  --project decepticon-a0

# Local verification
uv run pytest -q benchmark/product_runtime/tests/test_container_cgroups.py \
  packages/decepticon/tests/unit/benchmark/test_product_runtime.py
uv run ruff check benchmark/product_runtime
uv run basedpyright benchmark/product_runtime
```

Capture command result: `{"output": "/tmp/a0-20261225-r5", "stack_started": true, "status": "written"}` with exit code 0. Compose down returned 0.

## Raw artifacts

- `environment.json`
- `images.json`
- `images.csv`
- `image-layer-inventory.json`
- `public-web-build.json`
- `compose-up.json`
- `cli-up.json`
- `containers.json`
- `startup.json`
- `container-disk.json`
- `container-disk.csv`
- `startup-to-idle-peaks.json`
- `idle.json`
- `idle-samples.jsonl`
- `compose-down.json`
- `summary.json`
- `table.csv`
