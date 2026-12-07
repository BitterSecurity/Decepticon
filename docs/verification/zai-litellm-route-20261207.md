# Z.AI LiteLLM route verification

## Cause and change

Decepticon's Python `ChatOpenAI` client sends its output cap as `max_completion_tokens`. LiteLLM 1.88.1 rejects that parameter for its native `zai/` provider before it contacts Z.AI. The six generated catalog routes and dynamic `zai/` routes now drop that parameter at the proxy. Other provider routes retain their current behavior.

The pinned LiteLLM base image also lacks `yaml`, which `litellm_dynamic_config.py` imports at startup. The Decepticon LiteLLM Dockerfile now installs PyYAML 6.0.3 with its existing `xxhash` dependency.

## Local measurements

- `uv run model-catalog/generate.py --check`: passed. The generated catalog contains six `zai/` routes with `additional_drop_params: [max_completion_tokens]`.
- `uv run model-catalog/test_catalog.py -q`: 12 passed.
- `uv run --no-project --with pytest==8.4.2 --with PyYAML==6.0.3 pytest -c /dev/null packages/decepticon/tests/unit/llm/test_litellm_dynamic_config.py -q -k dynamic_zai_route_drops_unsupported_completion_cap`: 1 passed.
- In the pinned `ghcr.io/berriai/litellm:v1.88.1` image, a request with `max_completion_tokens=200` failed with `UnsupportedParamsError` for `zai`. The same request with `additional_drop_params=["max_completion_tokens"]` reached a local OpenAI-compatible mock provider and returned a completion. The provider received neither `max_completion_tokens` nor `max_tokens`.
- Starting the base image with Decepticon's startup script failed on `ModuleNotFoundError: No module named 'yaml'`. This check used the base image, not a rebuilt Decepticon image.

## Remaining gates

Dropping `max_completion_tokens` removes the per-request output cap for Z.AI. The provider may apply its own default or limit. This is an explicit compatibility tradeoff until the client and proxy can preserve a Z.AI-compatible cap.

The changed Decepticon LiteLLM image has not been rebuilt or exercised through the full proxy route. A real Z.AI credential was unavailable, so no provider-backed completion was measured. These gates remain open for a merge-ready PR.
