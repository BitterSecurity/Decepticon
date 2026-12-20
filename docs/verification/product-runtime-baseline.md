# Product-runtime Stage 0 baseline

Status: fail-closed behavior driver implemented; live product receipt not yet captured
Grounding revision: `a1b53389ede2262af38228e1bef9511f26f6db89`

This Stage 0 harness freezes the Python/LangGraph product boundary, workload,
ownership rules, metric arithmetic, trial policy, and write-once evidence format.
It does not change a production entrypoint and it cannot establish a Rust/Quantum
cutover or a resource-reduction claim. A passing file-backup subcheck is always
subordinate and cannot complete the whole-product goal.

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

## Measurement receipt placeholder

No product measurement has been run or fabricated in this change. The concrete
driver uses a pinned, trial-local nested Docker engine plus a local no-fallback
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
outer engine is gone. The nested-container-to-host replay route was exercised
with a real inner container and returned the frozen model fixture through the
engine gateway. This path still fails closed before an eligible `AttemptRecord`,
so its output is not a qualifying receipt.

Eligible attempts contain a fresh ownership inventory, closed correctness
evidence, and every scenario phase in order. Comparisons use phase-qualified
metrics, recorded idle noise bounds, and one retained host-noise replacement at
most. A product failure invalidates the run instead of allowing later favorable
trials to hide it.

The driver now keeps the TypeScript CLI PTY open, performs a deterministic red
bash turn, switches to the separate plan/Soundwave thread, proves a durable
question interrupt through the public API, quits without discarding it,
reattaches the exact thread, resumes the selected answer, and requires final
state/history sentinels. The replay endpoint emits streaming OpenAI-compatible
tool-call chunks and matches declared stable request fields without allowing a
live fallback. These paths still need live product execution. The next TDD units
must add MCP stdio, resumer no-op proof, dynamic OpenShell sandbox exact-ID
discovery/removal, cgroup-v2 CPU, complete <=100 ms RSS sampling, allocated-byte
roots, and monotonic boundaries. The parent task must then record:

- exact launcher and image identities;
- one retained warm-up and five eligible fresh trials;
- canonical local artifact path and compact receipt hashes;
- affected launcher tests and production-image build results;
- a separate exact-head independent reproduction;
- any failed/replacement attempt with reason, evidence reference, and lineage.

Until those items exist, the harness is useful for contract validation only and
the PR is not measurement-complete or merge-ready.
