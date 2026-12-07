# Model route validation check

## Cause

The CLI `/model` command accepted IDs outside its configured route candidates. A later LiteLLM 400 could include `ProxyModelNotFoundError`, but Python's first error check matched the word `proxy` and reported a connection failure before the missing-route classifier ran.

## Local checks

- A temporary Node 24 loader ran the actual `model.ts` command with TypeScript stripping. On `main`, `/model zai/glm-4.5` replaced an active `zai/glm-5.3` override and failed the assertion. On this branch, the unknown ID left the override unchanged; configured `zai/glm-5.2` and explicitly configured `custom/new-model` were accepted.
- `PYTHONPATH=packages/decepticon:packages/decepticon-core /home/catow/GIT/decepticon-quantum-kg-ingest-envelope/.venv/bin/pytest -c /dev/null -q packages/decepticon/tests/unit/llm/test_factory_classify_errors.py`: 31 passed. The reused virtual environment's package imports resolved to this worktree's source.
- Directly invoking the base and changed error functions with a 400 `ProxyModelNotFoundError` changed the result from `LLM proxy unreachable` to the missing-route message. A real `httpx.ConnectError` still reported an unreachable proxy.
- `git diff --check`: passed.

## Limit

The synchronous CLI command checks local configured route candidates. It does not query the running proxy's `/v1/models` inventory or verify provider entitlement. The changed command was not run inside a built CLI/TUI package, and the repository's Vitest dependency tree was unavailable in this task worktree. This issue remains open for the live inventory and end-to-end gate.
