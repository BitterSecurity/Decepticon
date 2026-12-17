# Placeholder provider configuration verification

## Latest main and full-suite rerun

The branch was rebased without conflicts onto `origin/main` `a37930b2`,
including the merged step-budget fix #1516 and MCP test typing fix #1612.
After isolating the no-provider
test, `PYTEST_XDIST_AUTO_NUM_WORKERS=4 make ci-test` passed 6,562 tests and
skipped 14. The same test also passed with a synthetic ambient OpenAI key;
before the fix, it failed under that condition. `go test ./...` passed in the
launcher; CLI model availability passed 11 tests and CLI typecheck passed.
The focused Rust role-model test again stopped before compilation with
coordinator exit 75 (Windows C: 2.0 GiB free against a 5 GiB floor; WSL
758.3 GiB free). Hosted Rust verification is required for this head.
At this base, `make ci-lint` passed Ruff check, Ruff format, and basedpyright
with zero errors. Before #1612 merged, it stopped on the pre-existing MCP
test typing error in `test_start_engagement_workspace.py:125`.

## Current-main verification after WorkStore fixes

The PR code was rebased without conflict onto `origin/main` `a08c4ee7`,
which includes the native Windows WorkStore owner and WAL initialization fixes.
At code head `cc616195`, the local Python LLM suite passed 921 tests, the
launcher `go test ./...` passed, CLI model availability passed 11 tests, CLI
typecheck passed, and Rust format and `git diff --check` passed. A focused
Rust role-model test was attempted through the shared coordinator and returned
75 before compilation (C: 2.0 GiB free; 5 GiB required). Hosted checks at
`cc616195` passed except Python's full test job: 6,557 passed and one failed.
The failing test assumed no ambient cloud credential, while CI exposed one.
With a synthetic `OPENAI_API_KEY`, the focused test reproduced that failure.
The test now injects an empty inventory for its no-provider preflight case;
the separate stock-template test retains coverage for placeholder exclusion.
The synthetic-key rerun passed both focused tests. Before that test-only fix,
the full local `make ci-test` run passed 6,560 tests and skipped 14. The hosted
suite will be rerun at the next pushed head.

A real local Ollama 0.11.10 server loaded the already installed
`qwen2.5:0.5b` model. Its native generation endpoint answered `PONG` in
5.72 seconds, including initial model load. With an isolated temporary HOME,
`decepticon-cli auth doctor --no-env-file --json` exited 0, resolved only
`ollama_local`, and confirmed that local method active. The Decepticon
`LLMFactory` selected `ollama_chat/qwen2.5:0.5b`; a LiteLLM library call to
the actual Ollama endpoint using that selected route returned `PONG` in
1.53 seconds. No operator credentials or configuration files were used. The
temporary Ollama server was stopped after the test.

This measured route selection and a live provider response. It did not run
the full LiteLLM proxy server or a LangGraph scan: the local proxy entrypoint
could not start because its optional `backoff` dependency is absent from this
worktree's Python environment. The normal execution route still does not call
`auth doctor` endpoint preflight; route-aware execution admission remains a
separate dependency.

Independent review found a direct SDK path that the automatic inventory check
did not cover. With a real custom endpoint and model but
`CUSTOM_OPENAI_API_KEY=your-custom-openai-key-here`, explicit `Credentials`
still produced a `custom/model-custom` chain. The focused regression failed
before the core resolver included the custom key in its placeholder inputs,
then passed. Review then found that treating the custom key as an opt-in signal
also admitted a key-only route with no endpoint. A second regression failed
before splitting placeholder veto inputs from opt-in key inputs, then passed.
The full Python LLM suite passed 923 tests after both fixes; Ruff check and
format passed for the two changed Python files. Existing base/model-only
custom SDK behavior remains covered by the prior chain test.

## Execution boundary audit

The placeholder predicate and model factory exclude template values from the
resolved model chain. The endpoint and loaded-model diagnostic in
`llm/preflight.py` is invoked by `decepticon-cli auth doctor` only. Normal
Python scan dispatch reaches the LangGraph server without invoking it, and
Rust Quantum uses its own role-model resolver. This PR therefore does not
establish a route-aware execution admission check for every model call. That
requires a separate server-side contract binding the selected model route,
including forced and role overrides, to local endpoint validation. The
desktop intake flow must treat that gate as a separate dependency.

The skip flag originally returned before provider inventory was checked.
With an empty resolved chain, the focused regression failed (`DID NOT RAISE
ModelPreflightError`); after moving the skip branch below the chain check,
the suite passed 50 tests. The flag now bypasses endpoint probes only.

## Latest-main verification, 2026-12-17

The PR branch was rebased onto `origin/main` `43e2f5ef8336ac7c0e053449c86dbcb93307474f`, including the merged Podman launcher PR #1369, without a conflict. At the rebased functional head `ab8c7ada354e618f7a11c51571deab5bccf4e90e`, the launcher `go test ./...` passed, the Python LLM suite passed 919 tests, the CLI model-availability suite passed 11 tests and CLI typecheck passed. Ruff check and format on the nine changed Python files, Rust format, and `git diff --check` passed. The existing Podman system-check changes remain in the rebased launcher and the full Go suite includes its tests.

The focused Rust role-model test was deferred before compilation with coordinator exit 75 because Windows C: had 4.2 GiB free, below its 5 GiB floor. This PR remains draft until that gate runs. The changed model placeholder policy is the prerequisite for the work-owned intake runner; a placeholder value must not claim a pending intake turn as if it were a real route.

This port starts from remote `main` at `5b1cca5c2dbef5227897b6fb59da6e09096ec37b` and was rebased onto `1de0738a200c84faedb4b9333147bcadd0d837a1` after test isolation PR #1496 merged. It carries the provider-validation change from PR #1413 without editing `CHAGELOG.md`. The old branch conflicted only in that generated file. The stock LM Studio URL plus placeholder model still existed on main before this port.

The port also aligns the Python, Go, TypeScript, and Rust placeholder predicates for the exact values `na`, `todo`, and `replace_me`. Before this correction, Python rejected them while the launcher, CLI, or Rust runtime could accept them. Each language now has an explicit regression case. The previously failing hosted Ruff format check is addressed on the three named Python files.

| Local check, 2026-12-17 | Result |
| --- | --- |
| `uvx ruff format --check` and `uvx ruff check` on all nine changed Python files | Passed. |
| `uv run --extra mcp pytest -q` on the three affected LLM unit files | 352 passed. The first run had one host-dependent failure because a real OAuth credential file was visible; the test now uses a disposable `HOME`. |
| `go test ./internal/config ./internal/migrate ./cmd` | Passed. |
| `go test ./...` from `clients/launcher` | Passed across launcher packages. |
| `npm --workspace @decepticon/cli test -- src/commands/modelAvailability.test.ts` | 11 passed. |
| `npm --workspace @decepticon/cli run typecheck` | Passed after building `@decepticon/streaming`. |
| `cargo fmt --manifest-path runtime/quantum-agent/Cargo.toml --all --check` and `git diff --check` | Passed. |
| `bash scripts/dev-rust.sh --focused test --locked --lib role_models` | Deferred before compilation, exit 75: C: 4.8 GiB free against the 5 GiB floor; WSL 755.9 GiB free against the 20 GiB floor. |

In a disposable real PTY, an existing `.env` with a real LM Studio URL and `LMSTUDIO_MODEL=todo` entered the onboarding wizard instead of skipping it. Ctrl+C returned `setup cancelled: user aborted`; the `.env` SHA-256 stayed `06867b6b134e4716e33a12c1ac85cc3c9060c5229cb680ee2d12efefb440a643`. The pinned `huh/v2` keymap uses Ctrl+C for quit, so onboarding copy now names that key. The test used temporary `HOME` and `DECEPTICON_HOME` and did not alter operator settings. Two preliminary piped-terminal attempts sent Escape before the prompt and timed out; they are not counted as a cancellation result.

A broader `packages/decepticon/tests/unit/llm` collection failed before running tests because existing import-time test stubs insert a bare `httpx` module into `sys.modules`; `langgraph_sdk` later expects `httpx.HTTPStatusError`. This reproduces without the affected test selection and is outside this provider-validation change. The focused tests and isolated factory file passed. The installed `uv` also warns that it does not recognize the repository's `exclude-dependencies` setting, but it installed the locked dependencies and ran the focused tests.

Rust role-model tests and a complete application build have not run at this head because the shared build slot has not admitted compilation. The interactive smoke checked placeholder rejection and cancellation only; it did not prove successful provider setup or a live LLM response.

The disposable TTY directory `/tmp/decepticon-placeholder-onboard-j1OpIz` remains after cleanup was blocked: automatic review rejected `rm -rf`, and exact-path cleanup could not remove a read-only Go module cache file. No permission change or broader deletion was attempted.

Review follow-up: all four languages now reject embedded `__MODEL__` and `<resource>` template markers. Before the fix, the added predicate tests failed twice in Python and once in Go. After the fix, the Python placeholder suite passed 48 tests, the Go config package passed, and a focused CLI doctor test passed. TypeScript and Rust gained matching regression cases; the TypeScript runner was not installed in this review worktree, and the Rust focused test was deferred by the shared slot at 4.2 GiB C: free. A targeted basedpyright run on `cli/auth.py` passed with zero errors after moving its lazy import outside the preflight exception block. Full `make ci-lint` passed Ruff but failed on an unrelated existing optional-subscript diagnostic in `tests/unit/mcp_server/test_start_engagement_workspace.py:125`. The parent PR branch must rerun TypeScript and hosted checks after this follow-up is applied.

At the rebased PR head, the TypeScript model availability suite passed 11 tests and CLI typecheck passed. With #1496 on main, `timeout 120 uv run --extra mcp pytest -q packages/decepticon/tests/unit/llm` passed 919 tests with exit 0. The earlier LLM collection limitation is resolved. Hosted Python CI passed on the pre-rebase review-fix head; exact rebased-head checks remain pending.

## Explicit remote-first fallback review fix

Independent review at `3d0d3bb4` found that an explicit
`openai_api,ollama_local` priority made a failed Ollama fallback fatal even
though OpenAI was first. The new regression test failed before the fix
(`1 failed, 48 deselected`) and passed afterward (`1 passed, 48 deselected`).
The fix requires a local endpoint only when it is first in the resolved chain.

At the corrected head, `uv run --extra mcp pytest -q packages/decepticon/tests/unit/llm`
passed 920 tests. A disposable-home run
through the real `auth_inventory()` resolved
`['openai_api', 'ollama_local']` with explicit priority and returned one warning,
zero checked local methods for a simulated Ollama HTTP 503. Ruff check, Ruff
format check and `git diff --check` passed. Rust local verification remains
blocked by the shared build slot while C: is below 5 GiB.
