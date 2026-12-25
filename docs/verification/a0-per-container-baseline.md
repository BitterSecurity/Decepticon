# A0 per-container baseline

Status: one completed per-container measurement is recorded in
[a0-per-container-baseline.json](a0-per-container-baseline.json). These rows are
not a Stage 0 outer-cgroup total.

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

The completed run used `--image-tag dev`, project `decepticon-a0`, 30 seconds of
stabilize, and 60 seconds of idle. CLI readiness reported `ok=true`,
`graph_id=decepticon`, and `assistant_count=1`. The harness timer
`startup_elapsed_seconds` was `87.053`. That timer runs from compose up through
idle sampling and disk inspection. One-shot services
`openshell-gateway-init` and `openshell-public-web-image` exited 0 and have no
idle sample. The committed JSON keeps the measured numbers and drops container
IDs, start timestamps, and host cgroup paths. Secret values were absent from
the raw `result.json`.

Idle samples:

| Service | memory.current bytes | memory.peak bytes | cpu usage_usec delta |
| --- | ---: | ---: | ---: |
| postgres | 129376256 | 137592832 | 185690 |
| litellm | 780275712 | 1118167040 | 958338 |
| neo4j | 1145901056 | 1156546560 | 561308 |
| sandbox | 69382144 | 71860224 | 90019 |
| langgraph | 484708352 | 499843072 | 1107071 |
| cli | 73490432 | 132415488 | 49237 |
| openshell-gateway | 85057536 | 86966272 | 96540 |
| skillogy | 172621824 | 183865344 | 496167 |
| time-window-resumer | 104886272 | 107896832 | 55491 |

Disk samples from `docker inspect --size`:

| Service | SizeRw bytes | SizeRootFs bytes |
| --- | ---: | ---: |
| postgres | 20480 | 318603264 |
| litellm | 73728 | 1485717504 |
| neo4j | 268582912 | 876761088 |
| sandbox | 65536 | 3923791872 |
| langgraph | 36864 | 484012032 |
| cli | 16384 | 658018304 |
| openshell-gateway-init | 16384 | 184897536 |
| openshell-public-web-image | 4096 | 110571520 |
| openshell-gateway | 36864 | 184918016 |
| skillogy | 172032 | 204701696 |
| time-window-resumer | 4096 | 483979264 |

These per-container rows are not summed. They do not replace the Stage 0
outer-cgroup total.
