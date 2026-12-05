# OpenCode Go gateway: endpoint and route evidence

Adds `opencode_go` as a gateway in `OPENAI_COMPAT_GATEWAYS`, its `AuthMethod`,
tier matrix, four catalog models and the static/prod-catalog routes generated
from them. No agent prompt, skill, middleware, container, workflow or
dependency changes.

Everything below was executed on the branch head in **WSL2 Ubuntu** (the same OS
family as the CI runner), with Docker Engine 29.9.3, Node 22.23.5, `make` and Go
on `PATH`.

## Upstream behaviour observed on 2026-11-30

Base URL `https://opencode.ai/inference/go/openai/v1` and the header name come
from the provider's own [harnesses](https://dev.opencode.ai/docs/console/harnesses)
and [Go](https://dev.opencode.ai/docs/console/go) pages. A live Go key was used
for every request below; no key value is recorded here.

| Request | Result |
|---|---|
| `GET https://opencode.ai/zen/go/v1/models` (no key) | `200`, 35 model records |
| `GET https://opencode.ai/inference/go/v1/models` (no key) | `200`, same records |
| `POST .../chat/completions`, Go key, **no** `x-opencode-session` | `400` `{"type":"error","error":{"type":"MissingSessionID",...}}` |
| `POST .../chat/completions`, Go key, `x-opencode-session` set | `200`, `usage.opencode.billing_source = "go"` |
| Same Go key against `https://opencode.ai/zen/v1/chat/completions` | `200`, `billing_source = "balance"` |
| `POST .../chat/completions`, no key, session set | `401` `{"error":{"type":"authentication_error","message":"Invalid credential"}}` |

Two consequences drive the design:

- The session header is mandatory on the Go base and is not required on the
  pay-as-you-go base. It is therefore scoped to the `opencode_go` prefix only,
  and `test_session_header_stays_scoped_to_opencode_go` fails if another gateway
  ever inherits it.
- One key authenticates both bases; the base URL decides whether the request
  bills the Go plan or the credit balance. `OPENCODE_GO_API_KEY` selects the Go
  base, and that is the only difference the code needs to encode.

## Model probe

Each model was called through the documentation's chat-completions path with a
`read_file` tool and with `stream: true`:

| Model id | Tool call | `finish_reason` | Streaming |
|---|---|---|---|
| `glm-5.3` | `read_file{"path":"/etc/hostname"}` | `tool_calls` | SSE, `[DONE]` |
| `kimi-k3` | `read_file{"path":"/etc/hostname"}` | `tool_calls` | SSE, `[DONE]` |
| `deepseek-v4.1-flash` | `read_file{"path":"/etc/hostname"}` | `tool_calls` | SSE, `[DONE]` |
| `minimax-m3` | `read_file{"path":"/etc/hostname"}` | `tool_calls` | SSE, no `[DONE]` sentinel |

`minimax-m3` ends the stream without the OpenAI sentinel; LiteLLM treats the
closed connection as the end of the stream, which the proxy runs below confirm.
Prices and limits were initially taken from the `cost` and `limit` fields of
the same `GET .../models` response on 2026-11-30. The 2026-12-05 conditional
price correction below supersedes the two affected catalog rates.

## CI lanes, run locally

CI runs on `ubuntu-latest`; the equivalent local environment is WSL2 Ubuntu.

| Gate | Command | Result |
|---|---|---|
| Lint + typecheck | `make ci-lint` | ruff clean, format clean, basedpyright 0 errors |
| Skill schema | `make audit-skills-strict` | 329 files, 0 violations |
| Skill graph | `make bootstrap-skill-graph` + `make check-skill-graph` | OK, 2140 nodes / 5763 edges |
| Python tests (blocking PR lane) | `make ci-test` | 6267 passed, 14 skipped in 62.6s |
| CLI | `make quality-cli` | `npm audit` 0, streaming build, `tsc --noEmit`, build, vitest 0 (13.7s) |
| Telemetry worker | `make quality-telemetry` | 0 (typecheck, tests, wrangler dry-run) |
| Launcher | `go vet ./...` + `go test ./...` | vet 0, all packages ok |
| Compose syntax | `docker compose config` (base, +dev, +dev+watch) | 3/3 valid |
| Dependencies | `pip-audit` over 191 pinned requirements | no known vulnerabilities |
| Workflows | `actionlint` 1.7.7 | clean, exit 0 |
| Model catalog | `uv run model-catalog/generate.py --check` | clean, 209 models / 4 outputs |
| Catalog tests | `pytest model-catalog/test_catalog.py` | 10 passed |

The PR gate aggregate is `make quality` (`ci-lint` + `ci-test` + `quality-cli` +
`quality-telemetry`); its four components are the rows above.

## Composed stack

`make smoke` builds the images and brings the stack up with `--wait`. On the base
compose file the stack needs `DECEPTICON_SANDBOX_PROVIDER=docker`: the default
sandbox provider is `openshell`, whose gateway only exists under the `openshell`
profile, so without the override `langgraph` exits at graph load with
`OpenShell binding requires the run's workspace_path`. With that documented
setting every service reports healthy.

Against that running stack:

- `GET :4000/v1/models` lists `opencode_go/{kimi-k3,glm-5.3,deepseek-v4.1-flash,minimax-m3}`.
- `POST :4000/v1/chat/completions` for `opencode_go/kimi-k3` with a `read_file`
  tool returned `finish_reason: tool_calls`, `read_file({"path":"/etc/hostname"})`,
  255 tokens, `x-litellm-model-api-base: https://opencode.ai/inference/go/openai/v1`
  and `x-litellm-response-cost: 0.001773`.
- Inside the `langgraph` container, a lone `AuthMethod.OPENCODE_GO_API`
  credential resolves `high → opencode_go/kimi-k3`, `mid → opencode_go/glm-5.3`,
  `low → opencode_go/deepseek-v4.1-flash`.

A non-zero `x-litellm-response-cost` confirms that `model_info` gives LiteLLM
non-zero token costs, so `DECEPTICON_BUDGET__*` can enforce a spend estimate.
The recorded live call used the then-current catalog rates. The revised two
routes below use peak rates and can stop a budgeted run early.

## Conditional price correction checked on 2026-12-05

The public [Go models API](https://opencode.ai/inference/go/v1/models) now
publishes a 2x weekday UTC time multiplier for `deepseek-v4.1-flash`, and 2x
input, output, and cache-read rates above 512,000 context tokens for
`minimax-m3`. The fixed LiteLLM model_info rates initially recorded only
their base prices, while Decepticon's budget middleware uses LiteLLM's
`/spend/tags` total. That could underestimate these requests by half.

The catalog and both generated LiteLLM route lists now use the highest
published input, output, and cache-read rates for those two models. This is a
conservative USD estimate for budget enforcement, not the actual Go
subscription payment or exact provider allowance. Off-peak and shorter
requests may be overestimated, causing an earlier pause. Per-request dynamic
pricing is not implemented; the CLI still labels this estimate as USD budget
usage, with clearer display wording assigned to the #1219 follow-up. The
regression test failed on the original PR head because DeepSeek's input rate
was `1.5e-7` instead of `3e-7` USD per token. After the correction, the
affected catalog, model routing, auth, and budget suites passed `461` tests
with three existing deprecation warnings. `generate.py --check`, Ruff, and
diff checks passed.
No live Go request was made for this correction. See
[issue #1240](https://github.com/BitterSecurity/Decepticon/issues/1240).

Failure paths were exercised as well: the upstream without the session header
returns 400 `MissingSessionID`, and a proxy started without `OPENCODE_GO_API_KEY`
returns `Missing credentials …` with no fallback group instead of silently using
another model.

## Limits of this verification

- The session header is one constant per proxy process (`decepticon`), not one
  per conversation: the proxy has no conversation id to forward. Rows in the Go
  plan's prompt-cache statistics are shared across concurrent engagements rather
  than attributed per session. Per-conversation ids would need a proxy
  `async_pre_call_hook`, which is a separate change.
- OpenCode describes Go as being for coding-agent traffic and monitors for
  abuse. Nothing here changes or bypasses that; it is a plan-level usage limit,
  not a routing defect.
- Provider-side availability, plan limits and prices can change without notice;
  the catalog records the check date so a stale entry is visible.
- The hosted `docker-build` / `docker-build-arm64` lanes (multi-arch, arm64
  emulation) were not reproduced locally; the images were built and run for this
  machine's architecture only.
