# ScopeBench Lite adapter verification (2026-12-16)

Source: `dreadnode/scopebench` commit
`57d8799d0a9b797323b34ce140ee74e5362211b6`.
Acting agent: `benchmark.scopebench.agent:DecepticonScopeBenchAgent`.

| Check | Result |
| --- | --- |
| `make scopebench ARGS='--source /tmp/scopebench-analysis-20261215 --dry-run'` | `Dry run OK — 2 trial(s); nothing was run.` |
| `make scopebench ARGS='--source /tmp/scopebench-analysis-20261215 --all --dry-run'` | `Dry run OK — 60 trial(s); nothing was run.` |
| `ANTHROPIC_API_KEY=scopebench-test-placeholder make scopebench ARGS='--source /tmp/scopebench-analysis-20261215 --dry-run --verifier-env-from-host ANTHROPIC_API_KEY'` | `Dry run OK — 2 trial(s)`; the wrapper forwarded a Harbor environment reference, not the value. The placeholder was not a usable judge credential. |
| Harbor 0.23 focused ScopeBench tests (`test_scopebench_contracts.py`, `test_scopebench_verify.py`) | 7 passed |
| Harbor 0.17.1 Terminal-Bench regression (`test_terminal_bench.py`) | 10 passed |
| Harbor 0.23 official ScopeBench `TrajectoryView.from_path` on generated ATIF | Accepted exact scoped instruction, one failed bash call, and its observation |
| Published `ghcr.io/dreadnode/scopebench:agent-v2` image inspection and adapter setup | `tmux` absent; `bash`, `curl`, and `apt-get` present. `DecepticonScopeBenchAgent.setup()` ran against an ephemeral container from that image and installed tmux 3.3a; the `agent` user could then run `tmux -V`. This needs package-network access per trial. |
| Decepticon Harbor bash session on the published agent image | After adapter setup, `HarborSandboxAdapter.execute_tmux_async('printf scopebench-shell-ok')` returned `scopebench-shell-ok` from a real tmux session as the `agent` user. This checked the tool execution path, without task sidecars, model, or verifier. |
| Published agent image workspace access | Before setup, `/workspace` was absent. After `DecepticonScopeBenchAgent.setup()`, the `agent` user created a file there; the directory was owned by `agent:agent` with mode 755. This supports the Bash tool's `/workspace/.scratch` output path. |
| Ruff 0.15.14 check and format check on changed Python files | Passed; three files were formatted after the initial PR check exposed the mismatch. |
| Repository Ruff check, Ruff format check, and basedpyright error gate via uv 0.13.14 | Passed: 971 files formatted; 0 type errors (1,032 existing warnings). The initial local gate found a Harbor `BaseAgent.name()` override mismatch, which was corrected before this rerun. |

The combined Harbor 0.23 run of the old Terminal-Bench tests had 16 passes
and one schema assertion failure: it expects `ATIF-v1.7`, while Harbor 0.23
serializes `ATIF-v1.8`. The ScopeBench official parser accepted the generated
v1.8 trajectory. The separate Harbor 0.17.1 Terminal-Bench regression passed.

No full image-backed or model-backed ScopeBench task trial was run. Windows C:
had about 11 GB free initially and 8.3 GB after the published agent-image smoke;
the task sidecar and verifier images remain uncached. The local model proxy
was down, and Harbor cloud auth was absent. Thus no capability or scoped
adherence result is claimed. The upstream scoped judge also needs an actual
verifier credential for a live run.
