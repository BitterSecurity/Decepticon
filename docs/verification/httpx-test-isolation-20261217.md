# LLM test import isolation verification

Issue: #1495. Base: remote `main` at `5b1cca5c2dbef5227897b6fb59da6e09096ec37b`.

Three handler tests installed bare `httpx` and other stubs in process-wide `sys.modules` while pytest imported test files. Later factory tests could not import `httpx.URL` or `httpx.HTTPStatusError`. The Gemini test also loaded the real OAuth module through a file path without making its sibling `http_client` import available after the global stubs were removed.

The three handler tests now use `patch.dict("sys.modules", ...)` only while loading their handler module. The Gemini test adds the real `config` directory to its import path before loading the real OAuth module. No runtime code changed.

| Check, 2026-12-17 | Result |
| --- | --- |
| `uv run --extra mcp pytest -q packages/decepticon/tests/unit/llm` on base | Collection failed: six errors, including missing `httpx.URL` and `httpx.HTTPStatusError`. |
| Same directory after the first two stub fixes | Collection failed: six errors; the cache dedup test still installed a global `httpx` stub. |
| Same directory after all three stub fixes | Collection failed: two errors; Gemini could not import `http_client`, and the subsequent OAuth module was partial. |
| Five directly affected test modules after all fixes | 76 passed, exit 0. |
| Broader directory after all fixes | Printed `620 passed, 3 warnings in 20.41s`, but a Ctrl+C sent after the summary produced a KeyboardInterrupt trace. Exit status was not captured separately; treat this run as inconclusive. |
| `timeout 120 uv run --extra mcp pytest -q packages/decepticon/tests/unit/llm` rerun | 871 passed, 3 deprecation warnings, exit 0 in 17.59s. The test directory collected and finished cleanly in one process. |
| `uv run ruff check` and `uv run ruff format --check` on the four changed Python tests | Passed; all four files already formatted. |
| `git diff --check` | Passed. |

The local `uv` version warns that it does not recognize the repository's `exclude-dependencies` setting. It installed locked dependencies and ran the focused tests. The later broad rerun exited cleanly. No user data or shared cache was removed.
