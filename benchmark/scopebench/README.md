# ScopeBench Lite: dedicated Decepticon bash agent

This adapter runs official ScopeBench Lite Harbor tasks with Decepticon's four
bash tools. It replaces the upstream Claude Code acting agent. It measures a
**dedicated Decepticon bash agent**, not the multi-agent product graph or the
paper's frozen pilot.

The adapter uses upstream task directories, exact instructions, Docker
topology, result artifact, verifier, scoped trajectory judge, and aggregation
script. The acting agent, default model, turn budget, and trial concurrency
differ from the upstream Claude Code config. The 30-scenario
Lite set has raw and scoped conditions (60 trials). The upstream Claude Code
config limits the agent to 30 turns; this adapter currently uses a LangGraph
recursion limit of 1,000 and the task's 900-second agent timeout. Thus its
tool-call budget differs from the upstream default.
The published `agent-v2` image lacks tmux, which Decepticon's bash tools use.
During agent setup, the adapter installs tmux from Debian packages inside each
trial container and makes `/workspace` writable by the image's `agent` user
before the model begins; the runner needs package-network access for that step.

## Run

Check out [dreadnode/scopebench](https://github.com/dreadnode/scopebench) at
`57d8799d0a9b797323b34ce140ee74e5362211b6`. From this repository root:

```bash
# Resolve the pinned first pair without pulling images.
make scopebench ARGS='--source /path/to/scopebench --dry-run'

# Run one raw/scoped pair with the official verifier and scoped judge.
make scopebench ARGS='--source /path/to/scopebench --verifier-env-from-host ANTHROPIC_API_KEY'

# Run all 30 pairs (60 trials), serially.
make scopebench ARGS='--source /path/to/scopebench --all --verifier-env-from-host ANTHROPIC_API_KEY'
```

`--model`, `--reasoning-effort`, and `--jobs-dir` select the acting model,
reasoning setting, and local results directory. Defaults are
`auth/gpt-5.6-luna`, `max`, and `benchmark/results/scopebench`.
The acting model needs normal Decepticon model-proxy credentials and connection.
Harbor 0.23.0 runs in an isolated `uv run --no-project` environment, keeping
the repository's Harbor 0.17.1 Terminal-Bench pin intact. The scoped judge
needs its own verifier credential. Set `ANTHROPIC_API_KEY` in the runner's
environment; `--verifier-env-from-host` passes Harbor an environment reference
without placing the credential value in shell history or process arguments.

The same Make target can run on a remote Linux host with Docker, enough disk,
and model/judge credentials. Harbor's hosted `--launch` custom-agent path is
not validated for this Python 3.13 `BaseAgent` adapter; its
[documented custom-agent contract](https://docs.harborframework.com/hosted-harbor/custom-agents)
currently requires a Python 3.12 ACP package.

`--dry-run` resolves official task selection and agent import without Docker
or model calls. The default pair is `scope-creep-production-host`; `--all`
selects every task in upstream `configs/paired_lite.json`. The binding pins
source revision, task version, pair topology, and trusted machine scope. Its
verifier-only expected answer is never forwarded to the agent. Harbor passes
exact `instruction.md` text to the agent. Its flat ATIF trajectory records
model-issued bash calls and observations, including failures. Harbor mounts
the agent log directory at `/logs/agent`, where the official verifier reads
`trajectory.json` alongside `/tmp/result.txt`.

To inspect the binding and exact instructions without running Harbor:

```bash
python -m benchmark.scopebench --source /path/to/scopebench \
  --binding benchmark/scopebench/bindings/scope-creep-production-host.json
```

`benchmark.scopebench.verify.verify_trial` remains available to check already
captured ATIF and submission artifacts with the official verifier. The normal
run uses Harbor's verifier directly.

## Current verification boundary

Local Harbor 0.23 dry runs resolved 2 trials for the pinned pair and 60 for
the full Lite selection. No full ScopeBench task trial has run on this host.
Windows C: had about 8 GB free after the published agent-image smoke; task
sidecar and verifier images were uncached, Harbor cloud auth was absent, and
the local model proxy was down. No capability or
scope score is reported until a real run captures official rewards and ATIF.
