# Runtime package pins and Blue startup

Branch head before the Blue registry correction: `9b93164c`. The Compose command was rendered with `docker compose --env-file .env.example config --format json` using a disposable copy of `.env.example` as `.env`. A shell fixture ran that rendered command with only `uv`, `python`, and `langgraph` stubbed. The fixture did not start an image or install AutoBot.

The original command used `python -m decepticon.graph_registry 2>/dev/null || echo '{}'` inside command substitution. With a successful installer, a failing registry process exited the startup command with status 0 and started `langgraph`. A registry that returned `{}` also exited 0 and started `langgraph`. Both violate the requested Blue capability contract in [Blue Cell integration](../features/blue-cell.md), which says `/mode blue` selects the `autobot` graph.

The correction requires a successful registry command and a JSON object with a nonempty string `autobot` entry before exporting `LANGSERVE_GRAPHS`. The regression test renders the Compose command, applies Compose's runtime `$$` to `$` expansion, and executes it under `/bin/sh` with only the installer, registry call, and server process stubbed. The older strict-async test only searched command text and could split at an unrelated `else`; it now checks the launched command's arguments. `python3 -m pytest tests/test_compose_langgraph_command.py -q` passed 7 tests. The rendered-command fixture produced:

| Blue path | Shell exit | `langgraph` started |
| --- | ---: | --- |
| Installer exits 7 | 1 | No |
| Registry exits 8 | 1 | No |
| Registry returns `{}` | 1 | No |
| Registry returns `{"autobot":"x:y"}` | 0 | Yes |
| Blue disabled, registry would fail | 0 | Yes |

The fixture exercises the actual Compose shell shape and its startup decisions. It does not prove that the pinned `bs-autobot==0.1.1` installs in the current image, that its real entry point registers, or that the LangGraph API serves Blue. Those remain the local image and Blue-path gate for PR #1559. Windows C: had about 2.7 GiB free when this correction was made, below the shared build coordinator's 5 GiB minimum.

## Current-main replacement validation

The package pins and rendered command were reapplied to `main` `813a6132` in
`fix/runtime-pins-current-20261218`. The seven direct versions still match
`uv.lock`. The Compose command rendered with a disposable `.env` copy.
`pytest tests/test_compose_langgraph_command.py tests/test_runtime_graph_config.py -q`
passed 14/14, and actionlint v1.7.7 accepted the new workflow. A local Skillogy image build exited 75
before running: the shared slot measured Windows C: at 1.7 GiB free against
its 5 GiB floor, and WSL at 758.6 GiB against 20 GiB.

The new `blue-runtime-smoke.yml` builds the exact LangGraph image on a hosted
runner, runs the rendered Blue startup command with the real `bs-autobot`
installation, waits for the live `/ok` endpoint, and checks that the registry
and assistants API expose `autobot`. Its result must be recorded against the
exact PR head before this replacement can be called verified. The pinned
Skillogy and LiteLLM image builds also need exact-head results; their prior
results are linked in #1559. The smoke does not execute an AutoBot inference
run.

Two initial hosted runs exposed a runtime gap. At `0e4d8746`, the real
installation and `/ok` passed; the unfiltered assistants search returned only
its default first page. At `c8c17785`, the smoke requested `graph_id=autobot`
and received HTTP 404. The container log showed `bs-autobot==0.1.1` installed
and registry discovery returned `autobot.agent.autobot:graph`, but the live
server had loaded only the graphs from the static `langgraph.json`. An exported
`LANGSERVE_GRAPHS` value did not change what `langgraph dev` served in this
image. The startup now renders a same-directory LangGraph config from the
discovered inventory and passes it with `--config`. Tests cover retained
server settings, corrected built-in paths, required AutoBot, and a failed
config-render path. At `ebfd8f5c`, LangGraph used that generated config but
failed to load AutoBot. AutoBot 0.1.1 declares `autobot.agent.autobot:graph`,
yet supplies `graph` through module `__getattr__`; the LangGraph loader looks
for a concrete export. Decepticon now points the Blue graph to a small adapter
that exports a real `graph` from AutoBot's public factory. At `29a195e5`,
the factory then failed because the smoke supplied an Ollama standalone model
without the optional `langchain-ollama` integration. AutoBot's documented
co-deploy path uses `DECEPTICON_LLM__PROXY_URL`, proxy key, and
`DECEPTICON_BLUE_MODEL` through `langchain-openai`, which the LangGraph image
already carries. The smoke now supplies that gateway configuration and checks
registration without inference. Startup requires either the gateway model or
an explicitly configured standalone `AUTOBOT_MODEL`. This correction needs an
exact-head hosted API result.

At `da48ad68`, [the Blue smoke](https://github.com/BitterSecurity/Decepticon/actions/runs/50105681145/job/154488835051)
passed: the container installed `bs-autobot==0.1.1`, served `/ok` by probe 11,
returned `autobot.agent.autobot:graph` from plugin discovery, and advertised
the AutoBot assistant through the live API. The smoke did not invoke the graph
or contact a model. Exact-head LangGraph, LiteLLM and Skillogy image builds
also passed. Independent review found no source blocker, but identified that
the new scripts were absent from image and smoke path filters; both filters
were corrected before readiness. The final head must pass again.
