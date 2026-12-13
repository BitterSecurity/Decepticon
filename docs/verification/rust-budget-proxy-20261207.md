# Rust Quantum budget proxy boundary, 2026-12-07

The Rust server now has source wiring for the existing budget policy. A positive
cap mounts `BudgetMiddleware` on coordinator, standard specialist and planning
graphs at the `budget` slot. It derives the selected model and every possible
fallback using the same `model_override` and `run_controls` readers as the
inner model middlewares. The proxy adapter reads `/model/info` and
`/spend/tags` through the model base URL and key file. It rejects an absent or
zero-priced route before asking for spend or invoking the model. Both input
and output token prices must be nonzero for every deployment behind a model
name. Unknown or wildcard-only routes are conservatively rejected while a
cap is enabled.

Read-only inspection of the running pinned LiteLLM v1.88.1 local smoke proxy
returned HTTP 200 from `GET /model/info` with a `data` array of six
`auth/*` routes. Each had `model_name` and `model_info`, but both token prices
were zero. This confirms the response shape and also means those smoke routes
cannot demonstrate an enforceable USD cap. `GET /spend/tags` returned HTTP 500
in that smoke container; its cause was not established. The middleware retains
Python's fail-open behavior on a spend read error, so a cap is **not** guaranteed
to stop spending while this endpoint fails. A priced proxy with working spend
storage is required for the live acceptance gate. No key or environment
contents were recorded.

The source tests use a loopback Axum proxy with a positively priced model,
an unpriced fallback, and tagged spend rows. They cover a below-cap model
call, a spend-at-cap rejection, and a price rejection before spend/model work.
An additional test uses the published Quantum `ChatOpenAi` to assert that
budget tags reach the HTTP request as top-level `metadata.tags`.
One regression explicitly records the inherited fail-open behavior when the
mock `/spend/tags` returns HTTP 500.

The branch first merged `main` at `69fd2b05` in commit `78f4837c`, then
merged `main` at `299db997` in commit `2228b424`. The second merge conflicted
only in `CHAGELOG.md`; the budget proposal and merged runtime-status/CLI
entries were preserved. The first isolated Cargo attempt exposed five tests
calling `Graph::invoke` without `Arc<Graph>`. After fixing them, the six
proxy-specific tests passed. On the second merged source, locked offline
`cargo test --all-targets --quiet` passed 362 library tests with six ignored,
plus two server, four time-window and one operator API tests; the live-model
test was ignored because this run had no provider key. All-targets Clippy
with `-D warnings`, Rustfmt and `git diff --check` passed.

A current-image build, a real priced LiteLLM proxy with working spend storage,
and a live CLI/TUI budget flow remain unmeasured. This evidence does not
establish v3.0.0 parity.

On 2026-12-08, the branch merged main `b7af821d` (model output-cap parity)
in commit `a40de25d`. The budget server wiring and model factory changes
merged without a source conflict; only `CHAGELOG.md` required a resolution.
The shared build policy now admits work with at least 5 GiB free on C:.
At branch head `78c826cf`, the six proxy tests passed. Locked
`cargo +1.100 test --all-targets -- --test-threads=1`, all-targets Clippy
with `-D warnings`, Rustfmt and `git diff --check` also passed. The test
run included the partial Neo4j startup test. Tests requiring a live model
or disposable Neo4j were ignored. C: had 9.86 GiB free after these checks.
The real priced LiteLLM spend backend, live CLI/TUI budget flow and final
Docker image remain unmeasured.

## Latest main source integration (2026-12-08)

Merged remote main `75e3f1ddf7b928fa3d05ddd511999d7600badfc8`
into the clean #1298 task branch without force push. Only `CHAGELOG.md`
conflicted; the proposed budget entry and newer merged history were kept.
On combined code head `a83cc458`, Rustfmt, locked Cargo metadata without
dependency builds, and `git diff --check` passed. Earlier Cargo and Clippy
results predate this merge.

Windows C: free space was 5,356,576,768 bytes after these source checks,
below the user-set 5 GiB build admission. Current-source Cargo, priced
LiteLLM `/spend/tags`, final image, and live CLI/TUI cap behavior remain
unmeasured. This PR remains a draft.

## Priced LiteLLM spend measurement (2026-12-13)

An isolated Docker Compose stack used the existing pinned LiteLLM v1.88.1
image, PostgreSQL 17 on tmpfs, and a local mock OpenAI-compatible completion
endpoint. The configured `budget-smoke` route had explicit input and output
prices of $0.00001 and $0.00002 per token. `GET /model/info` returned HTTP 200
with that priced route. A completion using 50 input and 20 output tokens
returned HTTP 200. With the middleware's exact metadata tags
`engagement:default-engagement` and `agent:default-engagement:recon`,
`GET /spend/tags` returned HTTP 200 and $0.0009 for each tag after asynchronous
spend logging completed. The mock completion generated a unique response ID
per call to avoid LiteLLM's duplicate-record handling. This measures the
proxy's real pricing and database-backed tag spend path without contacting an
external provider or charging an account. The earlier HTTP 500 observation
came from a different smoke instance without usable spend storage; it does not
describe the database-backed path measured here.

The isolated stack uses its own Compose project and does not alter the user's
normal Decepticon stack. With its live `/v1`, key file and recorded spend, the
opt-in Rust test `live_litellm_spend_blocks_at_cap` passed (1/1): a $0.0008
engagement cap rejected the graph call with `Budget exceeded` before the
counting model ran (zero calls). This measures the live LiteLLM read path,
priced-route check, and Quantum budget middleware together. The live CLI/TUI
path remains unmeasured; the default Compose backend is still Python.

On this merged-main source, `cargo +1.100 test --locked --all-targets
-- --test-threads=1` and `cargo +1.100 clippy --locked --all-targets --
-D warnings` both exited 0 through the shared build slot. The full suite kept
its documented opt-in live tests ignored. `cargo +1.100 fmt --all` formatted
the added live test; `git diff --check` passed. An independent read-only review
found no new blocking defect in route pricing, spend parsing or graph wiring.
It confirmed that spend failures still skip enforcement by design, and that
inventory pricing is cached for 60 seconds. The isolated Compose containers,
network, and temporary key/configuration files were removed after testing.

The final `containers/quantum-agent.Dockerfile` build passed on the same source
in 12 minutes 50 seconds. Local image
`sha256:1ac48d2f9886936155160a8a72650542ed446f4fdd1b72e37f4ad194f02e6dbd`
ran as UID 10001. With a disposable model key, a forced local test route and
the $0.0008 engagement cap set, its health check reached `healthy`, `GET /ok`
returned HTTP 200, and `POST /assistants/search` returned HTTP 200 with 21
registered assistants. This startup smoke did not call a provider or exercise
the CLI/TUI. The temporary container and key file were removed; the verified
image remains available locally for follow-up work.
