# LM Studio first-response route, 2026-12-28

Base: `origin/main` at `07b2fa689be8b2578caf5533ab03fbccb828bf46`.
Related: [#1649](https://github.com/BitterSecurity/Decepticon/issues/1649),
[#2093](https://github.com/BitterSecurity/Decepticon/issues/2093),
[#1494](https://github.com/BitterSecurity/Decepticon/pull/1494),
[#2047](https://github.com/BitterSecurity/Decepticon/pull/2047).

## Cause and boundary

The launcher onboarding probe accepts a host-side `127.0.0.1` fallback for
`host.docker.internal:1234`. The LiteLLM container instead calls the configured
`host.docker.internal` address on the Docker bridge. A server bound only to
loopback can therefore pass onboarding and fail its first proxy request.
The standard LM Studio wizard also writes `LMSTUDIO_MODEL` without a separate
`DECEPTICON_MODEL` override, but `collect_requested_models()` did not collect
that field. Before the fix, generating the actual `config/litellm.yaml` with a
synthetic standard LM Studio environment produced zero `lm_studio/*` routes.
The proxy could return HTTP 400 for the first call even when LM Studio itself
listed the selected model. The test reproducing this failed before the fix and
passed after `LMSTUDIO_MODEL` became a dynamic route source.
The default LM Studio CLI bind is `127.0.0.1`; [LM Studio documents the bind
setting](https://lmstudio.ai/docs/cli/serve/server-start) and its
[Serve on Local Network option](https://lmstudio.ai/docs/developer/core/server/serve-on-network).
LM Studio [recommends API tokens](https://lmstudio.ai/docs/developer/core/authentication)
when exposing the server beyond loopback; the setup guide explains how to set
`LMSTUDIO_API_KEY` for that case.

The new start check runs **inside the actual LiteLLM service** after Compose
readiness and before the engagement start marker. It checks the upstream
`/v1/models` and the registered proxy `/v1/models` route. An unavailable LM
Studio primary blocks startup; an unavailable secondary LM Studio fallback
warns while a working primary can proceed. The check does not send an
inference request or alter the user's local model server. LM Studio's
[JIT loading](https://lmstudio.ai/docs/developer/core/headless)
can list downloaded models that are not loaded yet, so a listed ID establishes
route visibility, not a successful generation.

## Measured local checks

- A synthetic `/v1/models` HTTP server bound to `127.0.0.1:12349` returned
  `host_http=200`. A disposable `postgres:17-alpine` Docker bridge container
  with `host.docker.internal:host-gateway` printed `container_exit=1` and
  `Connection refused` for the same endpoint.
- The same synthetic server bound to `0.0.0.0:12349` returned `host_http=200`;
  the same container printed `container_exit=0`.
- With locally cached `ghcr.io/bittersecurity/decepticon-litellm:2.2.2`,
  `DECEPTICON_TEST_LMSTUDIO_BRIDGE_IMAGE=ghcr.io/bittersecurity/decepticon-litellm:2.2.2 go test ./cmd -run TestLMStudioContainerRoute -count=1 -v`
  passed. The actual Python probe rejected the loopback-only fixture and
  accepted the bridge-reachable fixture (2 bridge subtests passed).
- `go test ./... -count=1` from `clients/launcher` passed all packages.
- The actual base YAML generation test failed before the Python route fix:
  `assert any(route["model_name"] == "lm_studio/fixture-model" for route in routes)`
  was false. The focused LM Studio dynamic-config suite now passes (4 tests).
- A source-built LiteLLM image `sha256:1050a75971ed7337b63a7fed3496490e0d0085680f03b6e71784d2793b397812`
  was built through the shared full-build slot (exit 0). Running
  `python3 scripts/maintenance/qualify_proxy.py sha256:1050a759...` returned
  exit 0: the standard LM Studio env advertised `lm_studio/fixture-model`,
  POST `/v1/chat/completions` returned `fixture response` through the proxy,
  and the legacy placeholder-only env still advertised no route and returned
  HTTP 400 without reaching the fixture.
- `python3 -m pytest tests/ci/test_release_qualification.py -q -k ProxyQualificationTest`:
  2 passed. `uvx ruff check` and `uvx ruff format --check` passed on the
  changed Python files.

The wider dynamic-config Python suite reported 325 passed and 16 failed in
this local environment because tests importing the full Python agent package
could not import `deepagents`. Those failures do not exercise the changed
dynamic-config helper; they are not counted as a passing full suite.

No LM Studio server was listening on `127.0.0.1:1234` in this environment,
and `host.docker.internal` did not resolve from the WSL host. The real LM
Studio model response and published v3 launcher remain unverified here.
These results do not close #1649: the published latest release is still
v2.2.2, and its post-release telemetry criterion is outstanding.

## 2026-12-29 rebase and session model check

The PR was replayed onto Decepticon main `64b1e9af`. The launcher now evaluates
the model that its interactive CLI will receive: `--model`, then the process
environment, then the installed `.env`. A cloud session model skips the LM
Studio prestart probe; an explicit `lm_studio/` model checks that selected
model in both the upstream list and LiteLLM route list. Background and desktop
service starts do not claim a per-session CLI override.

- Focused Go session-model tests and `go test ./... -count=1` passed across all
  launcher packages. The rebased dynamic-config file's focused Python suite
  passed 341 tests using the workspace virtual environment. `git diff --check`
  passed.
- An opt-in bridge rerun in this cloud used the disposable
  `python:3.12-slim-bookworm` image and rootless Docker 29.9.2. The
  loopback-only fixture was refused as expected, but a host fixture bound to
  `0.0.0.0` was also unreachable from the bridge container. The container
  resolved `host.docker.internal` to `172.17.0.1`. This run is a failed local
  bridge qualification, not evidence of a deployed LiteLLM route regression;
  the earlier bridge pass above used a different Docker topology and the
  pre-rebase code. No actual LM Studio generation was measured on this head.

## 2026-12-29 current-main integration

The PR branch merged Decepticon `main` at `e67dd21c`, preserving the current
root changelog and the PR's Proposed entry. In this cloud the updated branch
passed `go test ./... -count=1` across the launcher packages, the dynamic
LiteLLM configuration suite (341 Python tests), the proxy qualification tests
(2 tests, 4 subtests), Ruff check/format and `git diff --check`. These checks
use synthetic fixtures. The installed release and a real LM Studio generation
remain unverified; exact-head hosted image and first-response checks are still
required before merging the PR.

The review also reproduced Python `urllib` forwarding a synthetic Bearer
credential when `/v1/models` redirects to a second origin. Both container
probes now refuse HTTP redirects. A Go regression test executes the embedded
Python scripts against local redirect and destination servers, then asserts
that neither script contacts the destination with the synthetic LM Studio or
LiteLLM key. This checks credential handling in the actual probe scripts;
it does not establish a successful real LM Studio generation.

In a second rootless Docker probe, a disposable Alpine container with proxies
disabled could not connect to the host fixture through
`host.docker.internal:host-gateway` even when the fixture bound to `0.0.0.0`:
the name resolved to the isolated `172.17.0.1` gateway and the connection was
refused. The same fixture answered through two non-loopback host addresses
visible in this cloud. The launcher and setup guide now direct rootless Docker
users to set `LMSTUDIO_API_BASE` to an address reachable from the container;
this is topology-dependent guidance, not a verified LM Studio model response.
