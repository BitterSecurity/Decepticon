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
Rustfmt, manifest metadata and whitespace checks passed. Cargo tests, Clippy,
a current-image build, and a live spend-backed run have **not** run for this
branch because C: had about 7.4 GiB free, below the shared 10 GiB Cargo
admission. This evidence does not establish CLI/TUI or v3.0.0 parity.

The branch merged `main` at `69fd2b053d672dce5f9e471ef153f36da587029e`
in commit `78f4837c`. Only `CHAGELOG.md` conflicted; both entries were
preserved, and the already merged CLI route entry was corrected to "Merged".
Rustfmt, locked offline Cargo metadata, and `git diff --check` passed after
this merge. Full Cargo tests, Clippy, Docker and spend-backed measurements
remain pending on the merged source.
