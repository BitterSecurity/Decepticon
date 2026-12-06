# Rust sandbox web search envelope verification

Proposed PR: [#1237](https://github.com/BitterSecurity/Decepticon/pull/1237), based on `main` after merged [#1235](https://github.com/BitterSecurity/Decepticon/pull/1235). The active OpenShell web command remains Python.

## Source contract and design

Python `_cmd_search` rejects an unknown provider before calling `fetch`, then constructs one allowlisted query URL. Its fetch call uses desktop mode, no per-target RoE predicate, Phase 0 disabled, and the command's timeout, attempt budget and Playwright setting. A failed fetch returns an empty search response with `provider fetch failed: <summary>`; success parses provider hits and returns exit code zero.

Two shapes were considered. A pure envelope function accepting an already fetched result would make it possible to fetch an unknown provider before the gate. An async operation that owns the provider gate and accepts one fetch callback keeps the ordering in one place. The callback receives a typed request containing the allowlisted URL, desktop class, provider-only scope marker, disabled Phase 0, and caller-controlled timeout, budget and Playwright setting. The future network caller maps the provider-only marker to no per-target RoE predicate; OpenShell and the closed provider allowlist remain the network authority. This unit does not implement the network client or command parser.

## Local checks on 2026-12-05

- Python 3.13 `packages/decepticon/tests/unit/sandbox_web/test_main.py` passed **8/8**. Direct source recordings covered unknown provider, one DuckDuckGo hit, valid empty results, failed fetch, and a provider name containing a quote; Python `repr()` probes covered nonprintable Unicode. Unknown provider made zero fetch calls; accepted requests carried `device_class=desktop`, `scope_check=None`, `enable_phase0=False`, timeout 7, max attempts 3, and Playwright disabled.
- Six Rust integration tests compare those results and the typed callback request. `cargo +1.100 test --locked --manifest-path runtime/sandbox-web/Cargo.toml --test search_envelope -q` passed **6/6**. The all-target crate suite passed **96/96** after review corrections.
- `cargo +1.100 clippy --locked --manifest-path runtime/sandbox-web/Cargo.toml --all-targets -- -D warnings`, Rust format and `git diff --check` passed. Cargo tests and Clippy used `/home/catow/.local/bin/with-build-slot` and the existing shared target. C: retained about 2.4 GiB free; no fresh build target or Docker image was created.

## Public-web restack, 2026-12-06

The search envelope was rebased on #1235, #1234's public-web yt-dlp guard, and
#1233's dedicated public-web boundary. The envelope source is unchanged. Rust
format and `git diff --check` passed after rebase. The earlier 96/96 crate
result predates this restack; the shared build coordinator requires 25 GiB of
free C: space and deferred the focused #1234 Cargo gate at 6.6 GiB, so the
restacked crate had not yet passed its required local Cargo gate.

## Post-merge base acceptance, 2026-12-06

Rebased the search envelope onto `main` after #1235 merged. The search source
did not change. The Rust 1.100 all-target crate suite passed **97/97**, and
Clippy passed with `-D warnings`, through the shared build coordinator. The
current Python `test_main.py` suite passed **6/6**; its count differs from the
earlier 8/8 source result above. Direct mocked Python CLI probes confirmed
that an unknown provider makes no fetch call, and checked the DuckDuckGo URL,
desktop request options, success hits, failure summary, and Unicode error
format. Cargo format and `git diff --check` passed. No live provider request
was run.

## Limits

The callback is a testable boundary, not the network adapter. Its `SearchScope::ProviderAllowlist` marker requires a future caller to use no per-target RoE predicate while keeping the closed provider allowlist and admitted OpenShell policy. A future public-web caller must disable Playwright and use the guarded, address-pinned HTTP adapter; this unit only forwards its `enable_playwright` option. It does not add a Rust binary, argument parser, Playwright fallback or Docker cutover. The active `/execute` command remains Python. JSON object values match the source cases; byte-for-byte key order must be checked when the command writer is added. No live provider network request was made. The PR checks report CI and security results for the final revision.
