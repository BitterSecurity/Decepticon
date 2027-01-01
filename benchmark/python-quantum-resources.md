# Python and Quantum default Compose resource record

This record compares OS resource use of the last Python default Compose product with the current Rust and Quantum default Compose product. The numbers are a disclosed record. They are not a switch gate and not a completion gate. [GOAL.md](../docs/architecture/GOAL.md) judges the switch by feature parity on CLI, TUI, MCP, and the remaining product flows.

## Measured revisions

Python Compose SHA: `e040c11e78a87760913209fdffcd021c4b734ded`. That commit is the parent of `c5de48f71b384acaf769a62b64964a07eb35b1b1` (`feat(compose): start Quantum Agent from default Compose`). Default Compose on that SHA starts `langgraph dev`.

Quantum Compose SHA: `3e66a976ae34d26aed129100941bd54298efd474`. That SHA was live `origin/main` when the pairs ran and when this document was written. Default Compose on that SHA starts `decepticon-quantum-server`.

The last Python product cannot be measured from published `ghcr.io/bittersecurity/decepticon-langgraph:latest`. That tag is release `v2.2.2` and cannot run the `time-window-resume` command that `e040c11e` Compose ships. The Python langgraph image in this record was built from `e040c11e`. Inspect ID `sha256:817e2e0abdeb1025404204969e001c9cc22274b78d3f399f711a0160aebc0497`, Size `139705226`.

No published Quantum image was available. `docker pull ghcr.io/bittersecurity/decepticon-quantum-agent:latest` returned `denied`. Measured SHA `3e66a976` Compose had `pull_policy: build`. PR 1967 later removed that setting. This sentence names the measured SHA. It is not a claim about current main. The Quantum image in this record was built from `containers/quantum-agent.Dockerfile` at `3e66a976`. Inspect ID `sha256:5fceac85d43b28b8961c7c96f833c2ab7592f7c921dade2d9cf5e14bf51a437e`, Size `65144717`.

## Why the switch exists

The product goal is one Rust backend and the Quantum Agent runtime on every supported execution path. OSS users still download a Docker image and run Compose. After the default path runs on Quantum, this record discloses memory, CPU, disk, elapsed time, install size, idle memory, and idle CPU. A missed resource reduction does not hold the switch.

## Verdict

On this Ubuntu host, after warmup and 10 alternating pairs, the Quantum default stack used less idle working set, less peak memory, less ping CPU, less ping elapsed time, and less Compose start time than the last Python default stack. The Quantum default stack used more idle CPU-seconds and more runtime volume bytes. Every pair ping returned `MOCK-LOOPBACK-OK`. No run recorded `OOMKilled`. No run started `quantum-postgres`. No Quantum run started `langgraph dev`.

A direction is named only when at least 8 of 10 pairs agree and the absolute median pairwise difference exceeds the interquartile range of those differences. Every metric below met that rule. One noisy run is not a difference.

The idle-memory limiter is the shared LiteLLM and Neo4j containers, not the agent process. Median idle working set was about 987.05 MiB for LiteLLM and about 730 MiB for Neo4j on both sides. The agent-side idle working set was 282521600 bytes for Python `langgraph` plus 104427520 bytes for the Python resumer, against 27183104 bytes for Quantum `langgraph` plus 1937408 bytes for the Quantum resumer.

The idle-CPU limiter is Neo4j. Median idle CPU over the 60 second window was 40.940 seconds in Python Neo4j and 58.469 seconds in Quantum Neo4j. Quantum `langgraph` used 0.329 idle CPU-seconds. Python `langgraph` used 1.221 idle CPU-seconds.

## Host and method

The host was Ubuntu on a cloud VM with 4 cores, 15 GiB RAM, Docker 29.1.3, and Compose 2.40.3. Load average at pair start was `0.53, 1.15, 1.42`. The machine was not fully idle. Sides ran one after another, alternating, so both sides saw the same host.

Each run used default `docker-compose.yml` only. One Postgres. No `quantum-postgres`. The model route was host mock `custom/mock-loopback` on port `18080`. The mock returns the fixed sentinel `MOCK-LOOPBACK-OK`. Both sides set `DECEPTICON_SANDBOX_PROVIDER=docker`, the documented base-Compose override, because default OpenShell has no gateway on this path. The OSS launcher also starts the `openshell` profile. This record measures default Compose.

Warmup ran once per side and is excluded from the medians. Then 10 pairs ran. Odd pairs started Python first. Even pairs started Quantum first. Each run waited for Compose health, idled 60 seconds, then sent one ping: `Reply with exactly MOCK-LOOPBACK-OK and do not call tools.` Success required HTTP 200 and assistant body `MOCK-LOOPBACK-OK`.

Memory is the sum of cgroup working set or `memory.peak` across running Compose containers. CPU is the sum of cgroup `cpu.stat` `usage_usec`. Volume bytes are `du -sb` of the Compose project volumes after the ping.

## Pair medians

| Metric | Python median | Python range | Quantum median | Quantum range | Direction |
| --- | ---: | ---: | ---: | ---: | --- |
| Idle working set, bytes | 2472792064 | 2463145984 to 2497941504 | 2128717824 | 2078220288 to 2144403456 | Quantum lower, 10/10 |
| Peak memory, bytes | 3789703168 | 3774529536 to 3812089856 | 3433291776 | 3379470336 to 3446505472 | Quantum lower, 10/10 |
| Idle CPU, seconds over 60 s | 46.742 | 43.255 to 60.256 | 63.962 | 59.108 to 74.399 | Python lower, 10/10 |
| Ping CPU, seconds | 0.806 | 0.755 to 0.904 | 0.703 | 0.654 to 0.795 | Quantum lower, 9/10 |
| Ping elapsed, seconds | 1.425 | 1.249 to 1.638 | 0.665 | 0.646 to 0.736 | Quantum lower, 10/10 |
| Compose start, seconds | 50.330 | 49.982 to 51.068 | 40.387 | 39.926 to 45.691 | Quantum lower, 10/10 |
| Runtime volume, bytes | 625223712 | 625223705 to 625223714 | 628808319 | 628808311 to 629004926 | Python lower, 10/10 |

Python ping tokens were input 9056 to 9064 and output 7. Quantum ping tokens were input 1 and output 1 on every pair. The elapsed-time gap includes that prompt-size difference. Both sides returned the same sentinel.

## Image inspect Size

Shared default images on this host: LiteLLM `393555117`, sandbox `1213859272`, Skillogy `63618945`, Postgres `120156161`, Neo4j `355718156`. Sum `2146907651`.

Python default image sum, shared plus source-built langgraph: `2286612877`.

Quantum default image sum, shared plus source-built Quantum agent: `2212052368`. Quantum `quantum-db-init` reuses the Postgres image.

## Limits of this record

This is one host and one mock ping, not a full engagement. Default Compose was measured with the docker sandbox provider. Published Python `v2.2.2` was not a working last-Python stack. The Quantum image was built from source because the published tag was denied. GitHub Actions did not run for this record.
