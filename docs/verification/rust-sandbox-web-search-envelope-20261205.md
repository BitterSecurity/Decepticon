# Rust sandbox web search envelope verification

Proposed PR: [link pending](https://github.com/BitterSecurity/Decepticon/pulls), stacked on [#1235](https://github.com/BitterSecurity/Decepticon/pull/1235). The active OpenShell web command remains Python.

## Source contract and design

Python `_cmd_search` rejects an unknown provider before calling `fetch`, then constructs one allowlisted query URL. Its fetch call uses desktop mode, no per-target RoE predicate, Phase 0 disabled, and the command's timeout, attempt budget and Playwright setting. A failed fetch returns an empty search response with `provider fetch failed: <summary>`; success parses provider hits and returns exit code zero.

Two shapes were considered. A pure envelope function accepting an already fetched result would make it possible to fetch an unknown provider before the gate. An async operation that owns the provider gate and accepts one fetch callback keeps the ordering in one place. The callback receives a typed request containing the allowlisted URL, desktop class, provider-only scope marker, disabled Phase 0, and caller-controlled timeout, budget and Playwright setting. The future network caller maps the provider-only marker to no per-target RoE predicate; OpenShell and the closed provider allowlist remain the network authority. This unit does not implement the network client or command parser.

## Local checks on 2026-12-05

- Python 3.13 `packages/decepticon/tests/unit/sandbox_web/test_main.py` passed **8/8**. Direct source recordings covered unknown provider, one DuckDuckGo hit, valid empty results, failed fetch, and a provider name containing a quote; Python `repr()` probes covered nonprintable Unicode. Unknown provider made zero fetch calls; accepted requests carried `device_class=desktop`, `scope_check=None`, `enable_phase0=False`, timeout 7, max attempts 3, and Playwright disabled.
- Six Rust integration tests compare those results and the typed callback request. `cargo +1.100 test --locked --manifest-path runtime/sandbox-web/Cargo.toml --test search_envelope -q` passed **6/6**. The all-target crate suite passed **96/96** after review corrections.
- `cargo +1.100 clippy --locked --manifest-path runtime/sandbox-web/Cargo.toml --all-targets -- -D warnings`, Rust format and `git diff --check` passed. Cargo tests and Clippy used `/home/catow/.local/bin/with-build-slot` and the existing shared target. C: retained about 2.4 GiB free; no fresh build target or Docker image was created.

## Limits

The callback is a testable boundary, not the network adapter. Its `SearchScope::ProviderAllowlist` marker requires a future caller to use no per-target RoE predicate while keeping the closed provider allowlist and admitted OpenShell policy. This unit does not add a Rust binary, argument parser, workspace RoE loader, Playwright fallback or Docker cutover. The active `/execute` command remains Python. JSON object values match the source cases; byte-for-byte key order must be checked when the command writer is added. No live provider network request was made. GitHub Actions are unavailable due to account billing limits; no CI result is claimed.
