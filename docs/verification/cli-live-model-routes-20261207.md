# CLI model-route lookup on 2026-12-07

The CLI now reads the route IDs returned by LiteLLM `/v1/models` before it lists or selects a model. It keeps the existing override if the proxy rejects the lookup, does not respond, or omits the selected route. The synchronous tab completion still suggests locally configured candidates. Selection checks the proxy again, including after a picker choice.

The previous command accepted a locally configured route that the proxy did not list. The focused regression test failed against the previous source with `expected 'Model override set: auth/gpt-6.1-sol' to contain 'not registered on the LiteLLM proxy'`. After the change, three affected test files passed with 15 tests. The full CLI test suite passed with 303 tests across 40 files. `npm run build -w @decepticon/streaming` and `npm run typecheck -w @decepticon/cli` passed in the isolated worktree.

A running LiteLLM v1.88.1 smoke container returned HTTP 200 from `/v1/models` with six route IDs. It listed `auth/gpt-6-astra` and `auth/gpt-6.1-sol`, and omitted `zai/glm-4.5`. The probe read the container's configured master key internally and printed only route presence. This verifies the endpoint and response shape, not the rebuilt CLI image or a provider-backed model call. The CLI/TUI image and full Docker Compose flow still need a current-source run before this change can be treated as verified in the shipped stack.

With an empty temporary `.env`, `docker compose --profile cli --env-file .env config --format json` rendered `DECEPTICON_LITELLM_URL=http://litellm:4000` for the CLI service. The temporary file was removed after the check.
