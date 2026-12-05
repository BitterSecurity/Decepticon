# Browser cookie scope bridge verification, 2026-12-05

This branch fixes the browser-to-session cookie bridge on top of PR #1223. The Python sandbox web engine is active; the Rust sandbox web library remains a future local implementation. No deployment or OSS release is part of this branch.

## Mechanism and choice

Both Playwright templates serialized only cookie name, value and domain. Python then called `curl_cffi.Cookies.set(domain=...)`, which treats a nonempty domain as domain specified, and retried errors without a domain. The Rust injector retained Path and Secure when supplied but had no host-only field. These paths lost browser scope.

Two implementation shapes were considered: normalize cookies in the Python executor before calling the pool, or carry the browser envelope unchanged and enforce scope in each injector. The latter keeps the envelope as the single source of browser attributes and gives the active Python and future Rust consumers the same explicit contract. The JavaScript templates now emit `path`, `secure` and `hostOnly`, with host-only derived from the absence of a leading dot on Playwright's domain. [Playwright documents the cookie fields and leading-dot convention](https://playwright.dev/docs/api/class-browsercontext).

Python inserts a standard-library `Cookie` into the curl_cffi session jar. Host-only cookies have the actual host as their storage domain and `domain_specified=False`; domain cookies retain domain scope. Both retain Path and Secure, including the secure and host-only rules for `__Secure-` and `__Host-`. A failed or cross-host cookie is skipped without a broad fallback. Legacy envelopes without `hostOnly` infer it from the existing domain string and retain their default root path and non-Secure state. Explicitly scoped envelopes require domain, path and Secure fields, preventing a partial new envelope from silently broadening scope. [curl_cffi's cookie implementation](https://curl-cffi.readthedocs.io/en/v0.16.1/_modules/curl_cffi/requests/cookies.html) maps the standard CookieJar's `domain_specified`, path and Secure attributes into its request cookie format.

Rust deserializes optional `hostOnly` metadata, preserving old envelope compatibility. Its Secure field is optional on input so it can reject an incomplete new envelope while still accepting old envelopes without that field. It omits Domain for host-only cookies, keeps Path and Secure, and rejects a mismatched host or invalid host prefix.

## Local checks

| Check | Result |
| --- | --- |
| `node --check` on both Playwright templates | Passed |
| `python3 -m pytest -q packages/decepticon/tests/unit/sandbox_web` | 83 passed, 1 environment warning about unknown `asyncio_mode` |
| `uvx --from ruff==0.14.14 ruff check` and `ruff format --check` on both affected Python files | Passed |
| `cargo +1.100 fmt --manifest-path runtime/sandbox-web/Cargo.toml -- --check` | Passed |
| Shared-slot `cargo +1.100 test --manifest-path runtime/sandbox-web/Cargo.toml --locked --offline --all-targets` with two-job, no-incremental settings | 34 library, 5 learning, 4 session-pool and 9 transport tests passed |
| Shared-slot `cargo +1.100 clippy --manifest-path runtime/sandbox-web/Cargo.toml --locked --offline --all-targets -- -D warnings` | Passed |
| `git diff --check` | Passed |

The first Cargo attempt used the default rustc 1.89 and stopped at the crate's declared rustc 1.100 minimum before compilation. The `+1.100` run uses the installed required toolchain. The first full Rust run also exposed a test-only expectation that wreq retained a leading dot on stored Domain; wreq normalizes it away, so the assertion was corrected and the full crate passed. No live browser session, remote target, hosted CI, production Docker build or deployment is claimed here; the local tests exercise the cookie jar semantics and serialized contract.
