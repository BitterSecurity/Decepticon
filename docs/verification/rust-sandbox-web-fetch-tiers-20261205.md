# Rust sandbox web fetch tiers, 2026-12-05

This unit composes the existing Rust Phase 0 router with the probe and curl
grid. It does not change the Python command that OpenShell currently runs.

## Design choice

| Shape | Result and trace owner | Cost |
| --- | --- | --- |
| One new scheduler with Phase 0 logic inside it | Scheduler owns all progress | Copies the Phase 0 route contract into a large curl function. |
| A typed `FetchTiersOutcome` over the existing Phase 0 and `GridOutcome` | Phase 0 builds its terminal `FetchResult`; `GridOutcome` owns fall-through progress | A small wrapper inserts Phase 0 attempts into the grid trace. |

The second shape keeps the existing scheduler contract. It also exposes the
`GridOutcome` needed by a later browser wrapper. When a scope predicate is
provided, the wrapper checks entry RoE before Phase 0. Its first refusal is
final. On fall-through the grid checks the original URL again, so a later
refusal also blocks curl. The supplied predicate must be pure for consistent
RoE decisions across both checks.

Both enum payloads use `Box` because Rust 1.100 Clippy rejected the large
variant size difference when only one payload was boxed.

The shared `scheduler::profile_warning` constructor places a profile-loader
warning before Phase 0 attempts. Phase 0 failure and route exceptions precede
the probe. A Phase 0 success has zero curl attempts and a `phase0:<platform>`
profile. The result retains `GridOutcome` browser eligibility on curl failure;
safety refusals still suppress browser guidance.

## Source comparison

`runtime/sandbox-web/tests/generate_fetch_tiers_fixtures.py` executes the
current Python `_fetch_core` with `enable_phase0=True` and
`enable_playwright=False`. It mocks the Phase 0 HTTP callback and curl probe;
it does not contact the network. The committed JSON covers Phase 0 success,
fall-through to probe and grid, route exceptions, entry RoE refusal, loader
warnings, grid failure, and an unrecognized host. Rust integration tests
compare the full `FetchResult.to_dict()` values, content, and callback order.
Elapsed time is omitted because the original measures wall-clock duration.

## Local verification

On 2026-12-05, with Rust 1.100 and the shared build slot:

- `PYTHONPATH=packages/decepticon python3 runtime/sandbox-web/tests/generate_fetch_tiers_fixtures.py | cmp - runtime/sandbox-web/tests/fixtures/fetch_tiers.json` passed for nine source cases.
- `PYTHONPATH=packages/decepticon python3 -m pytest -q packages/decepticon/tests/unit/sandbox_web/test_fetch_chain.py` passed eight tests. Pytest emitted the environment's `asyncio_mode` configuration warning.
- `cargo +1.100 test --locked --manifest-path runtime/sandbox-web/Cargo.toml --test fetch_tiers` passed three new tests.
- `cargo +1.100 test --locked --manifest-path runtime/sandbox-web/Cargo.toml --all-targets` passed 72 tests across the library and integration targets at the final source head.
- `cargo +1.100 clippy --locked --manifest-path runtime/sandbox-web/Cargo.toml --all-targets -- -D warnings` passed.
- `cargo +1.100 fmt --manifest-path runtime/sandbox-web/Cargo.toml --check` and `git diff --check` passed.

The active OpenShell `/execute` sandbox still uses the Python engine. This
crate has no live Phase 0 HTTP or yt-dlp adapter and no browser fallback.
No image build or desktop UI check applies to this isolated library unit.

## Latest-main acceptance, 2026-12-06

The three PR commits were replayed onto merged `main` at
`f05293ebf8e1c60889d80a0ea62fcb25c535a184`. The implementation patch
under `runtime/sandbox-web/src` and `runtime/sandbox-web/tests` remained
byte-identical after removing Git's blob-index lines from the diff (SHA-256
`dded6dd2f2268856bdea0599d2091854544b70490b51909f93fe6e33f3ba82f1`).
Regenerating all nine Python source cases matched the checked-in fixture
byte for byte (SHA-256
`aa54b387db9d9a4a9d90c66754516d06f2184d938f16e144da7d59cb3b2983dd`).
The eight focused Python fetch-chain tests passed again. Pytest reported one
environment configuration warning for `asyncio_mode`. This acceptance does
not claim live network, browser, Docker or the active Python command path.
An independent review of the rebased source passed. The new base's cookie
changes do not interact with the fetch-tier composer. A future general
`web_fetch` command can omit the optional engagement-scope predicate, but the
tool and OpenShell execution boundary must make that choice explicitly.
Shared-slot Rust 1.100 all-target tests passed 72/72 on this latest base,
including the three fetch-tier integration tests.
Shared-slot all-target Clippy passed with `-D warnings`; Rust formatting and
`git diff --check` passed.
