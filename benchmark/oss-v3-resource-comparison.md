# v2.2.2 vs v3.0.0: Resource usage

Public `linux/amd64` releases, measured on 2027-01-02. v2.2.2 uses Python
and LangGraph; v3.0.0 uses Rust and Quantum Agent.

## Results

Runtime values below are medians for the agent container only.

| Metric | v2.2.2 | v3.0.0 | Reduction |
| --- | ---: | ---: | ---: |
| Agent image download size | 148.90 MB | 72.03 MB | 51.6% |
| Idle memory after conversation resume | 508.6 MiB | 59.6 MiB | 88.3% |
| Memory during questions, median sampled peak | 561.1 MiB | 66.7 MiB | 88.1% |
| CPU time per completed question | 1.922 CPU-s | 0.320 CPU-s | 83.4% |

| Runtime metric | v2.2.2 observed range | v3.0.0 observed range |
| --- | ---: | ---: |
| Idle memory | 507.40 to 509.50 MiB | 58.98 to 64.45 MiB |
| Sampled peak memory per question | 558.81 to 571.93 MiB | 64.32 to 74.65 MiB |
| CPU time per completed question | 1.164 to 3.702 CPU-s | 0.187 to 1.017 CPU-s |

## Test conditions

- Same shared WSL2 host: Ubuntu 24.04.2, 18 reported CPUs, 11.68 GiB RAM,
  Docker 29.6.1 with the `overlayfs` containerd snapshotter.
- Public installers and release images only, with versions and digests verified.
  v3 was measured first, its images removed, then v2 installed with separate fresh
  DB volumes. No source build or release modification.
- Both versions used the `eco` profile and ChatGPT OAuth with the same served
  model, `auth/gpt-6-astra`.
- Idle: restore the same six-turn conversation, recall its marker, wait 30 seconds,
  then collect 15 Docker working-set samples per version.
- Active: one untimed warmup, then ten identical arithmetic questions in a fresh
  transcript per version. Both completed 10/10 correctly, with zero tool calls.

## Measurement method

Image download size is the sum of compressed OCI layer bytes for `linux/amd64`,
using decimal MB. It does not measure installed disk use.

Active memory is cgroup v2 `memory.current - inactive_file`, sampled at nominal
250 ms intervals. The reported value is the median of the ten per-question
sampled peaks. Spikes between samples can be missed. Idle memory uses Docker's
working-set reporting with the same cache-subtraction convention.

CPU time is the change in cgroup `cpu.stat` `usage_usec` between Enter dispatch
and the correct answer plus ready footer. It includes background agent work
within that window. CPU-seconds measure consumption across cores, not response
time or CPU percentage.

## Limits

These are sequential observations from one session per version on a shared host.
Samples are correlated, and provider waits and background activity affect the
request windows. The results do not isolate Rust from other implementation
changes or establish general throughput, recon speed or whole-stack savings.

LiteLLM's compressed image grew from 393.54 MB to 456.80 MB, so smaller agent
images do not imply that every component shrank. Physical disk use and startup
speed lacked matched repeated measurements. No response-time improvement is claimed.

Both versions performed the bounded DNS/HTTPS checks, but neither completed the
recon workflow naturally. Those interrupted runs are excluded from the improvement
comparison. Failed warmup requests are also excluded from the successful-question
samples. The earlier Cloud host could not run both stacks because of disk limits.

## Evidence

[Raw measurements, image digests and replay scripts](evidence/oss-v3-wsl-20270102/README.md)
include the unchanged source data. From that directory, run:

```sh
python3 verify-active-evidence.py
python3 summarize-active-turns.py v2-active-turns.json
python3 summarize-active-turns.py v3-active-turns.json
```

[The full QA record](https://github.com/BitterSecurity/Decepticon/blob/3bd903d00a87219e24c95f4552028365df3b5892/benchmark/oss-v3-resource-comparison.md)
preserves installation history, trace findings and unmatched observations.
