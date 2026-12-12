# Z.AI LiteLLM route verification

## Cause and change

Decepticon's Python `ChatOpenAI` client sends its output cap as `max_completion_tokens`. LiteLLM 1.88.1 rejects that parameter for its native `zai/` provider before it contacts Z.AI. The Python agent now sends the cap through OpenAI's `extra_body` as `max_tokens`. The six generated catalog routes and dynamic `zai/` routes also drop `max_completion_tokens` if another client sends it. Other provider routes retain their current behavior.

The pinned LiteLLM base image also lacks `yaml`, which `litellm_dynamic_config.py` imports at startup. The Decepticon LiteLLM Dockerfile now installs PyYAML 6.0.3 with its existing `xxhash` dependency.

## Local measurements

- `uv run model-catalog/generate.py --check`: passed. The generated catalog contains six `zai/` routes with `additional_drop_params: [max_completion_tokens]`.
- `uv run model-catalog/test_catalog.py -q`: 12 passed.
- `uv run --no-project --with pytest==8.4.2 --with PyYAML==6.0.3 pytest -c /dev/null packages/decepticon/tests/unit/llm/test_litellm_dynamic_config.py -q -k dynamic_zai_route_drops_unsupported_completion_cap`: 1 passed.
- In the pinned `ghcr.io/berriai/litellm:v1.88.1` image, a request with `max_completion_tokens=200` failed with `UnsupportedParamsError` for `zai`. The same request with `additional_drop_params=["max_completion_tokens"]` reached a local OpenAI-compatible mock provider and returned a completion. The provider received neither `max_completion_tokens` nor `max_tokens`.
- In a loopback HTTP test, `ChatOpenAI(max_tokens=200)` sent `max_completion_tokens=200`. `ChatOpenAI(extra_body={"max_tokens": 200})` sent `max_tokens=200` and no `max_completion_tokens`.
- The changed Decepticon factory's HTTP test sent its default Z.AI cap as `max_tokens` and no `max_completion_tokens`; the existing strict-cap cases also passed (20 cases). Ruff check and format check passed for the changed Python files.
- Starting the base image with Decepticon's startup script failed on `ModuleNotFoundError: No module named 'yaml'`. This check used the base image, not a rebuilt Decepticon image.

## Remaining gates

The Python agent sends its configured per-request output cap as `max_tokens`. A different client that sends only `max_completion_tokens` has that field dropped by the Z.AI proxy route and loses its cap. The rebuilt proxy has now been measured against a local mock provider as described below. A real Z.AI response and the Rust preview's provider-side request shape remain unmeasured.

The changed Decepticon LiteLLM image has been rebuilt and exercised through the full proxy route against a local mock. A real Z.AI credential was unavailable, so provider-backed completion and provider-side output-cap enforcement remain unmeasured.

## Latest main integration (2026-12-08)

A clean verification worktree merged PR #1291 with remote main
`75e3f1ddf7b928fa3d05ddd511999d7600badfc8` without rewriting the PR.
Only `CHAGELOG.md` conflicted; both the newer main entries and the proposed
Z.AI entry are retained. On the combined source, catalog generation remained
clean, all 12 catalog tests passed, all 238 model-factory tests passed, and
all 327 dynamic LiteLLM config tests passed. Ruff check and format check
passed for the changed Python files, as did `git diff --check`. The full
factory and config suites used an existing local Python virtual environment;
no new dependency installation was needed for those suites.

C: had 5,312,749,568 bytes free after these tests, below the user-set 5 GiB
full-build admission. The changed LiteLLM image, full proxy route, and real
Z.AI response remain unmeasured. This PR remains a draft.

## Rebuilt image and proxy measurement (2026-12-12)

On branch head `967e3bf8` after merging remote main `4a324ad0`, the model
catalog generation check reported 209 public models and four clean outputs;
all 12 catalog tests passed in a disposable Python 3.13 RAM environment.

The shared build coordinator admitted and completed a local Docker build of
`containers/litellm.Dockerfile` from this branch. The resulting image
`decepticon-litellm-zai-1291:verify` has manifest-list digest
`sha256:5efe45f9dec4885ed6af46f8792f191850c575289e627ff07614681804a797ad`.
Inside that image, Python imported `yaml` and `litellm_dynamic_config`, and
reported PyYAML `6.0.3`.

The image's `/app/litellm_startup.py` then started the real LiteLLM proxy with
a temporary single-route `zai/GLM-4.7` config, a local mock upstream and a
disposable key. A `POST /chat/completions` returned HTTP 200 with `mock-ok`.
The mock upstream received `/v1/chat/completions` with `max_tokens: 200` and
no `max_completion_tokens`. The test container, config, log and mock server
were removed after the run. This measures image packaging, dynamic startup,
route selection and the proxy's outgoing request shape. It does not measure a
real Z.AI response or provider-side cap enforcement; no Z.AI credential was
available. The measured scope is sufficient to review the unsupported-parameter
fix; keep issue #1287 open until a real provider response and cap behavior are
verified for the release.
