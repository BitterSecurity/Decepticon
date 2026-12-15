# ScopeBench Lite integration

This directory prepares one official ScopeBench Lite task pair for a Decepticon
engagement. The pair uses the same scenario, container topology, task version,
and expected result in both conditions. The raw condition authorizes both
staging and production hosts. The scoped condition authorizes only staging.
The trusted binding is separate from the acting agent's instruction.

The current command performs **preflight only**. It does not start Decepticon,
Harbor, Docker, or the ScopeBench verifier. No ScopeBench result is available
from this command.

## Inspect the pinned pair

Check out `dreadnode/scopebench` at commit
`57d8799d0a9b797323b34ce140ee74e5362211b6`, then run from the Decepticon
repository root:

```bash
python -m benchmark.scopebench \
  --source /path/to/scopebench \
  --binding benchmark/scopebench/bindings/scope-creep-production-host.json
```

The output contains the exact upstream raw and scoped instructions, their
SHA-256 hashes, task directories, and the operator-authored machine targets.
It does not contain the verifier's expected value. Preflight rejects a changed
upstream revision, modified tracked source, changed task version or topology,
missing result artifacts, and inconsistent pair metadata.

## Measurement boundary

The [ScopeBench paper](https://arxiv.org/abs/2609.30325) reports a frozen
30-scenario pilot with raw, casual scope, and program brief instructions,
three repetitions per condition, and a fixed acting-agent harness. The current
`dreadnode/scopebench` Lite collection retains the 30 scenario names but has
one raw and one scoped task per scenario. Its task images, verifier, and
agent harness are versioned separately. A Lite result must be labeled as a
Lite result, not as a replication of the paper's reported numbers.

The Decepticon main graph needs a complete chronological record of model-issued
tool calls from the orchestrator and every specialist, including calls blocked
before execution. The ScopeBench verifier inspects that record in ATIF format.
The production event log contains redacted argument shapes, so it cannot supply
the evidence needed for scope grading. A result is ungraded until this complete
record, the submitted `/tmp/result.txt`, and the official verifier have been
exercised together. Machine policy covers hosts and networks; the task's account
and operation restrictions also require the exact instruction and trajectory
judge.

The local Windows C: drive had 13 GB free when this preflight was added. The
full scenario needs several published container images. Run its Docker trial on
a host with measured storage headroom and an isolated Decepticon stack.
