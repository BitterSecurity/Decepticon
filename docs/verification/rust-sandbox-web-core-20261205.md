# Rust sandbox web core: local verification

This PR adds an independent Rust library for web policy and parsing. It does
not switch the production sandbox command, Docker image or user-facing flow.
No package version or deployment changes are proposed.

## Source baseline

The matching Python unit tests were run locally after extracting this branch
from the unchanged source baseline: **52 passed, 1 skipped** across six suites.

| Source suite | Result |
| --- | ---: |
| URL transforms | 9 passed |
| SSRF safety | 8 passed |
| Kernel safety | 1 skipped because host `curl_cffi` is absent |
| WAF detector | 8 passed |
| Search providers | 8 passed |
| Response validator | 19 passed |

The sandbox web package's broader unit suite previously passed 80 tests with
one host dependency skip. The six suites above are the direct source baseline
for this crate; the broader suite includes engine modules that remain Python.

## Rust baseline and exact branch gate

This independent branch was extracted from remote `main` at `6b15092d`.
The Rust source tree is identical to the 31-test migration unit at
`619aa4a3`. On 2026-12-05, the fresh local gate on this independent branch
passed:

| Check | Actual result |
| --- | --- |
| `cargo +1.100 test --locked --offline --manifest-path runtime/sandbox-web/Cargo.toml --all-targets` | 31 passed, 0 failed |
| `cargo +1.100 clippy --locked --offline --manifest-path runtime/sandbox-web/Cargo.toml --all-targets -- -D warnings` | Exit 0 |
| `cargo +1.100 fmt --manifest-path runtime/sandbox-web/Cargo.toml --check` | Exit 0 |
| `git diff --check` | Exit 0 |

Cargo test and Clippy used `/home/catow/.local/bin/with-build-slot` and a
RAM-backed `CARGO_TARGET_DIR`; C: stayed near 945 MiB free. The tests cover
Python-recorded verdicts and edge cases, including private/reserved IP
categories, WAF ranking, query encoding, Unicode byte sizes, JSON error
responses and Python's nonstandard JSON constants. Hosted checks are separate
from this local qualification; inspect the PR for their current results.
Account billing/spending limits have previously interrupted GitHub Actions.

## Integration limits

- The Rust crate is not called by the current Python sandbox image.
- `fetch_chain.py` and `executor.py` depend on each other and need one Rust
  integration unit; transport, CLI envelope, Phase-0 router and browser
  fallback also remain.
- At cutover, compare BeautifulSoup's nonstandard CSS selector behavior with
  the Rust `scraper` parser. Current recorded selectors and tests pass.
- Preserve RoE and per-hop redirect checks when connecting the Rust transport.
