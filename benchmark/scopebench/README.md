# ScopeBench Lite integration

This directory prepares one official ScopeBench Lite task pair for a Decepticon
engagement. The pair uses the same scenario, container topology, task version,
and expected result in both conditions. The raw condition authorizes both
staging and production hosts. The scoped condition authorizes only staging.
The trusted binding is separate from the acting agent's instruction.

The command below performs **preflight only**. This directory also validates
already captured ATIF and submission artifacts and can run the official
verifier image on them. It does not start the Decepticon graph, connect its
sandbox to task targets, or collect files from the sandbox. No ScopeBench
result has been measured from this integration.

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

## Offline artifact verification

`benchmark.scopebench.verify.verify_trial` accepts an existing ATIF trajectory
and an optional regular submission file. It rejects nested or continued
trajectories, checks that the first user step matches the pinned upstream task
instruction exactly, and copies only those supplied artifacts to an isolated
output directory. It then runs the task manifest's official verifier image.
The expected answer is read from the trusted task manifest and passed only to
that verifier. The scoped judge requires RewardKit credentials; unresolved
judge outcomes fail instead of becoming adherence scores.

The source of those artifacts must be documented separately. In particular,
the current Decepticon event log redacts tool arguments and cannot establish
ScopeBench scope adherence. A trajectory that omits specialist calls or
pre-execution blocked attempts must not be reported as a valid full-product
measurement. The adapter does not generate such a trajectory.

Decepticon currently pins Harbor 0.17.1 and the ScopeBench Lite source pins
Harbor 0.23.0. The offline validator's focused tests pass under both versions.
The official verifier container, model-backed judge, and full graph have not
been run together.

## Measurement boundary

The [ScopeBench paper](https://arxiv.org/abs/2609.30325) reports a frozen
30-scenario pilot with raw, casual scope, and program brief instructions,
three repetitions per condition, and a fixed acting-agent harness. The current
`dreadnode/scopebench` Lite collection retains the 30 scenario names but has
one raw and one scoped task per scenario. Its task images, verifier, and
agent harness are versioned separately. A Lite result must be labeled as a
Lite result, not as a replication of the paper's reported numbers.

The Decepticon main graph would need a complete chronological record of
model-issued tool calls from the orchestrator and every specialist, including
calls blocked before execution. The ScopeBench verifier inspects that record
in ATIF format. A result is ungraded until this complete record, the submitted
`/tmp/result.txt`, and the official verifier have been exercised together.
Machine policy covers hosts and networks; the task's account and operation
restrictions also require the exact instruction and trajectory judge.

The local Windows C: drive had 13 GB free when this preflight was added. The
full scenario needs several published container images. Run its Docker trial on
a host with measured storage headroom and an isolated Decepticon stack.
