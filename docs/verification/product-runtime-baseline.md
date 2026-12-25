# Product-runtime Stage 0 baseline

Status: qualifying Python/LangGraph warm-up plus five trials passed
Grounding revision: `97d9caf508166ade41fe53314c0047daeec2c522`

This Stage 0 harness freezes the Python/LangGraph product boundary, workload,
ownership rules, metric arithmetic, trial policy, and write-once evidence format.
It does not change a production entrypoint and it cannot establish a Rust/Quantum
cutover or a resource-reduction claim. A passing file-backup subcheck is always
subordinate and cannot complete the whole-product goal. The A1 entry-point,
caller, and current/target owner inventory that uses this frozen path list is
[system-map.md](../architecture/system-map.md). The A2 LangGraph-compatible
runtime contract for that same default path is
[runtime-contract.md](../architecture/runtime-contract.md).

## Local contract gates

```bash
uv run pytest -q packages/decepticon/tests/unit/benchmark/test_product_runtime.py
uv run ruff check benchmark/product_runtime packages/decepticon/tests/unit/benchmark/test_product_runtime.py
uv run basedpyright benchmark/product_runtime packages/decepticon/tests/unit/benchmark/test_product_runtime.py
```

The stable evidence commands are:

```bash
python -m benchmark.product_runtime doctor --implementation benchmark/product_runtime/implementations/python-langgraph.v1.json --scenario benchmark/product_runtime/scenarios/stage0-v1.json --source-root "$PWD" --launcher /absolute/path/to/decepticon --allow-dirty
python -m benchmark.product_runtime baseline --implementation benchmark/product_runtime/implementations/python-langgraph.v1.json --scenario benchmark/product_runtime/scenarios/stage0-v1.json --source-root "$PWD" --launcher /absolute/path/to/decepticon --image-bundle /absolute/path/to/images.tar --allow-dirty --output /new/absolute/diagnostic-root
python -m benchmark.product_runtime baseline --implementation benchmark/product_runtime/implementations/python-langgraph.v1.json --scenario benchmark/product_runtime/scenarios/stage0-v1.json --source-root "$PWD" --launcher /absolute/path/to/decepticon --warmups 1 --trials 5 --output /new/absolute/task-root
python -m benchmark.product_runtime verify --run /absolute/path/to/run
python -m benchmark.product_runtime summarize --run /absolute/path/to/run --output /absolute/path/to/receipt.json
```

`doctor --allow-dirty` and `baseline --allow-dirty` are diagnostic-only;
qualifying capture always rejects a dirty tree, and the diagnostic path cannot
write a receipt. The measured head may descend from the grounding revision only
when every intervening path belongs to this instrumentation change. `summarize`
refuses to overwrite a receipt. `verify` checks the closed raw-artifact inventory,
all SHA-256 values, environment/ownership provenance, exact five-trial policy,
and deterministic summary. Missing, extra, traversing, symlinked, or changed
evidence fails verification.

## Measurement boundary and current evidence

The concrete driver uses a pinned, trial-local nested Docker engine plus a local no-fallback
replay endpoint and a fresh dogfood-shaped home containing read-only copies of
the complete Compose/config/container assets. It derives and freezes the rendered
11-service `cli`/`openshell` closure. The nested engine gives each attempt a
dedicated image data root, OpenShell root, daemon socket, host-network namespace,
labeled task volume, and pinned daemon image digest. The static launcher and
synthetic home are copied into that volume, so the launcher, Compose project, and
product services share one filesystem and network boundary. The synthetic home
includes the launcher's documented first-run sentinel and disables telemetry; it
does not contact GitHub. Cleanup scopes inner Compose resources by project and
immutable ID, then removes the exact labeled outer engine container and task
volume. A stopped outer container is still cleaned, and repeating cleanup
converges without deleting an unrelated resource. Partial PTY output and
lifecycle inventory are retained, and full cleanup is recorded only after the
outer engine is gone. Root-owned data-root contents are removed through an exact
validated bind mount after the outer container stops; the harness never targets
the source tree or a shared Docker root.

The baseline command converts the first `SIGTERM` into a normal termination
request while an attempt is active. That gives the same stack and outer-engine
`finally` scopes time to finish and retain a failed attempt instead of abandoning
owned resources. Retained evidence classifies this boundary as `TERMINATED`, not
as product startup or behavior failure. The handler restores the process default
after that first request, so a second `SIGTERM` remains an explicit forced stop
rather than an unbounded cleanup wait.

Two ownership shapes were evaluated. Summing inner containers was rejected
because it can double-count nested cgroups while omitting the launcher, inner
daemon and short-lived control processes. The selected shape includes one exact
outer DIND cgroup. Every product process and nested container is below that one
owner, while the host driver, replay fixture and shared host Docker daemon stay
outside it. The owner is bound by full container ID, host PID plus start ticks,
and the live unified cgroup path. CPU remains a cgroup counter delta. Polling
samples from two readers offset by 50 ms remain in the raw evidence, but they do
not infer the phase memory peak. Each phase resets and reads the kernel-owned
[`memory.peak`](https://docs.kernel.org/admin-guide/cgroup-v2.html#memory-interface-files)
through one file descriptor from a pinned, controlled-external helper outside
the product scope. The helper starts before each phase, exits afterward, and is
removed by exact name. A helper reset, read, exit, cleanup, or identity failure
invalidates the attempt. Allocated disk counts deduplicated file blocks from
the dedicated engine data, OpenShell and task-volume roots.

Eligible attempts contain a fresh ownership inventory, closed correctness
evidence, and every scenario phase in order. Comparisons use phase-qualified
metrics and recorded idle noise bounds. The harness does not replace a failed
attempt because it has no frozen, independently measured classifier that can
separate host noise from product contention. Every failed attempt is retained
and aborts the run instead of allowing later favorable trials to hide it.

The driver keeps the TypeScript CLI PTY open, performs a deterministic red
bash turn, switches to the separate plan/Soundwave thread, proves a durable
question interrupt through the public API, quits without discarding it,
reattaches the exact thread, resumes the selected answer, and requires final
state/history sentinels. `/quit` completion is the real CLI process exit, not a
cosmetic terminal-paint echo; normal submissions retain the rendered-input
anti-coalescing gate. The replay endpoint emits streaming OpenAI-compatible
tool-call chunks and matches declared stable request fields without allowing a
live fallback.

Diagnostic 39 completed the real 11-service product path, all 15 replay
requests, all 11 correctness checks, MCP, resumer and both cleanup owners.
Independent review then proved that its resource probe selected the outer
container's `init` leaf instead of the owning `docker-<id>.scope`. Nested
container siblings were therefore outside the measured subtree. Its 29 metric
values and eligible flag are superseded and must not be used as a baseline.
The compact non-qualifying receipt is retained outside the repository at
`artifacts/stage0-diagnostics/boundary-39-metrics-passed/attempt.json`, SHA-256
`03945da180a7582e6d26cc821372dc599e11f8a3194635326931d7eaf9f47f47`.
It proves the product behavior boundary only. A live DIND topology probe after
the review selected the exact scope ancestor and observed higher CPU and memory
at that root than at the `init` leaf.

Diagnostic 41 repeated the complete path at source head `6cfc5642`. It selected
the exact `/system.slice/docker-<id>.scope` owner, recorded `product_started=true`,
passed all 15 replay steps, 11 correctness gates, 29 phase metrics, MCP, resumer,
and both cleanup owners. Its compact evidence is retained outside the repository
at `artifacts/stage0-diagnostics/boundary-41-root-scope-passed/`. The attempt
hash is `a2df515943ca1cc2a794835b9b02d251a69dde3f0319d7ba6f339ebadb0e0181`.
This remains one diagnostic attempt and does not satisfy the qualifying trial
distribution. The first qualifying run at source head `bb6d8899` retained an
eligible warm-up, then aborted at trial 1 without replacement. The startup
polling stream had one
409,781,652 ns gap against the frozen 200,000,000 ns limit, so the previous
sampler-derived peak was correctly rejected as `MEASUREMENT_INCOMPLETE`. Both
cleanup owners completed. A focused DIND probe measured the individual proc and
cgroup reads below 12 ms, while a live cgroup-v2 probe proved that same-FD
`memory.peak` reset and read captures a 64 MiB tmpfs workload. The kernel peak
boundary above replaced the invalid inference and required a new qualifying run.

Diagnostic 43 at source head `1cdcf79c` then completed the corrected boundary:
all 15 replay requests, 11 correctness gates, seven phases, 29 valid metrics,
MCP, resumer and both cleanup owners passed. Exact post-run queries returned no
product engine, task volume or controlled-external peak helper. Its compact
non-qualifying evidence is retained at
`artifacts/stage0-diagnostics/boundary-43-kernel-peak-passed/` with attempt
SHA-256
`8d2bacdcb8c7cbcf1a381af14b8910bc7c44b37735d01b4394a3c67fb741f0e6`.

The first clean-source qualifying run at `1cdcf79c` passed one warm-up and five
measured trials. PR security scanning then found that the synthetic host source
used `0555/0444` permissions before projection. The corrected boundary keeps
the host source owner-only at `0500/0400` and changes only the exact static paths
in the isolated task volume to `0555/0444`. Diagnostic 44 at `98bfaf2a` passed
the real 11-service path, all 15 replay requests, all 11 correctness checks, 29
valid phase metrics, and both cleanup owners. Exact post-run engine, task-volume,
and measurement-helper queries returned zero. Its compact evidence is retained
at `artifacts/stage0-diagnostics/boundary-44-permission-split-passed/` with
attempt SHA-256
`cc6677500e228e584901470e4c16e2b0131f6812e1e18a0e9ee69205af4f1927`.

The replacement clean-source run `stage0-20261220T232257Z-7e60c861` measured
the corrected exact head `98bfaf2a`. Its one warm-up and five measured trials
passed without replacement or failure. Every attempt has seven phases, 29 valid
metrics, 11 passing correctness checks, and both cleanup owners complete. The
copied canonical run passes `verify` and its closed SHA-256 inventory. Its
manifest SHA-256 is
`6b30b91b7cc6eba65a8658124630d3de677c779cc04de023b2d8b7b863ba1801`, and its
write-once receipt SHA-256 is
`c22a2b0366a7e5471249d6fc43b9eac078b4b263544b97385823c9ddf4105c50`.

Across the five measured trials, startup elapsed time has a 138.191 s median
and a 135.166 to 146.386 s range. Startup CPU time has a 462.133 CPU-s median
and a 431.184 to 482.138 CPU-s range. The installed-size median is 7.772 GiB.
The startup kernel-peak median is 7.753 GiB, with a 7.396 to 7.819 GiB range.
The representative task has a 24.674 s median and a 23.766 to 25.472 s range.
Its CPU-time median is 32.262 CPU-s, with a 30.656 to 33.174 CPU-s range. Its
kernel-peak and allocated-disk medians are 7.804 GiB and 8.737 GiB. Shutdown
elapsed time has a 24.474 s median and a 24.154 to 24.620 s range. These values
describe the Python/LangGraph baseline only. They do not compare a Rust/Quantum
candidate. Canonical evidence is retained at
`artifacts/stage0-baselines/python-langgraph-98bfaf2a/`.

The parent task must still record:

- affected launcher tests and production-image build results;
- a separate exact-head independent reproduction;
- every failed attempt with reason, evidence reference, and cleanup state.

This completes the Python/LangGraph distribution only. It is not a Rust/Quantum
reduction claim and does not satisfy the whole-product goal. Candidate capture,
paired comparison, installed upgrade behavior, legacy removal and final
remote-main product validation remain mandatory.
