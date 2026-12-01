# OpenCode Go gateway: endpoint and route evidence

Adds `opencode_go` as a fourth-path gateway in `OPENAI_COMPAT_GATEWAYS`, its
`AuthMethod`, tier matrix, four catalog models and the static/prod-catalog
routes generated from them. Nothing else changes: no agent prompt, skill,
middleware, container, workflow or dependency is touched.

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
closed connection as the end of the stream, which the proxy calls below confirm.
Prices and limits in `catalog.json` are the `cost` and `limit` fields of the
same `GET .../models` response, checked on 2026-11-30.

## Repository checks

Run from the branch head with the repo's `uv` environment:

```
uv run model-catalog/generate.py --check
  oss: 209 public models, 4 outputs; clean
.venv/Scripts/python.exe -m pytest model-catalog/test_catalog.py -q
  10 passed
uv run pytest packages/decepticon/tests/unit/llm/test_litellm_dynamic_config.py \
  packages/decepticon/tests/unit/llm/test_models.py \
  packages/decepticon/tests/unit/cli/test_auth.py -q
  405 passed
uv run ruff check .
  All checks passed!
uv run ruff format --check .
  943 files already formatted
uv run basedpyright
  0 errors, 968 warnings, 0 notes
```

`uv run model-catalog/test_catalog.py` cannot run as written on Windows: the
script's own `pytest.main(["-c", "/dev/null", ...])` resolves `/dev/null` to an
unreadable `dev::Users::…` path. Running the file through pytest directly is the
same suite and passes.

## Full suite, compared with `main`

```
pytest packages/decepticon/tests/unit packages/decepticon-core/tests tests -q --tb=no \
  --ignore=packages/decepticon/tests/unit/mcp_server \
  --ignore=packages/decepticon/tests/unit/sandbox_browser

branch (this commit set):  5877 passed, 67 failed, 46 skipped, 11 errors
main   (6b15092d):         5872 passed, 67 failed, 46 skipped, 11 errors
```

The failing/erroring node ids are the same 78 on both trees (compared with
`comm`), so this change introduces none. Two causes were inspected:
`installer/test_install_sh.py` fails on `bash` path translation (exit 127) and
`reporting/test_evidence_contract.py` on a 32,767-character environment variable.
The remaining suites (`tools/test_browser_native_*`, `tests/agent_parity/test_replay.py`,
`test_roe_materialization.py`, `test_release_dependencies.py`, `tests/ci/…`) were
not diagnosed here; they are only confirmed to fail identically on `main`. The
`mcp_server` and `sandbox_browser` directories are excluded because they fail
collection on `main` as well, for a missing optional `mcp` package and the
POSIX-only `fcntl` module.

## Proxy verification

Three LiteLLM proxies were started from PyPI (`uv run --isolated --with
"litellm[proxy]"`), each on loopback with a throwaway master key.

1. **Generated static config** (`config/litellm.yaml`, port 4011). `/v1/models`
   lists `opencode_go/{kimi-k3,glm-5.3,deepseek-v4.1-flash,minimax-m3}`. A tool
   call to `opencode_go/kimi-k3` returned `finish_reason: tool_calls` with
   `read_file({"path":"/etc/hostname"})`, 277 tokens, and response headers
   `x-litellm-model-api-base: https://opencode.ai/inference/go/openai/v1`,
   `x-litellm-response-cost: 0.002091`. `glm-5.3`, `deepseek-v4.1-flash` and
   `minimax-m3` answered `ok` through the same config.
2. **Dynamic config** from `merge_dynamic_models` over `main`'s
   `config/litellm.yaml` with `DECEPTICON_MODEL=opencode_go/minimax-m3` and
   `DECEPTICON_MODEL_PATCHER=opencode_go/deepseek-v4.1-flash` (port 4012).
   `opencode_go/minimax-m3` returned `200` with
   `x-litellm-response-cost: 4.818e-05`; `opencode_go/does-not-exist` returned
   `400` instead of reaching a provider.
3. **Failure path** (port 4013, static config, `OPENCODE_GO_API_KEY` unset).
   The request returned `500` with `Missing credentials. Please pass an
   api_key…` and no fallback model group, so a missing key fails loudly.

Because LiteLLM reports a non-zero `x-litellm-response-cost`, `model_info`
prices are real token costs and `DECEPTICON_BUDGET__*` caps keep working on
these routes. That is why the catalog records the published per-token rates
rather than `$0` plus a `pricing_zero_reason`.

## Limits of this verification

- Docker was not running on this machine, so the full compose stack
  (`make smoke`, `docker compose up`) was not exercised; the proxy-level checks
  above use the same generated config the container mounts.
- The session header is one constant per proxy process (`decepticon`), not one
  per conversation: the proxy has no conversation id to forward. Rows in the
  Go plan's prompt-cache statistics are therefore shared across concurrent
  engagements rather than attributed per session.
- OpenCode describes Go as being for coding-agent traffic and monitors for
  abuse. Nothing here changes or bypasses that; it is a plan-level usage limit,
  not a routing defect.
- Provider-side availability, plan limits and prices can change without notice;
  the catalog records the check date so a stale entry is visible.
