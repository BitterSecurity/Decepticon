# Browser cookie scope bridge verification, 2026-12-05

This branch fixes the browser-to-session cookie bridge on top of PR #1223. The Python sandbox web engine is active; the Rust sandbox web library remains a future local implementation. No deployment or OSS release is part of this branch.

## Mechanism and choice

Both Playwright templates serialized only cookie name, value and domain. Python then called `curl_cffi.Cookies.set(domain=...)`, which treats a nonempty domain as domain specified, and retried errors without a domain. The Rust injector retained Path and Secure when supplied but had no host-only field. These paths lost browser scope.

Two implementation shapes were considered: normalize cookies in the Python executor before calling the pool, or carry the browser envelope unchanged and enforce scope in each injector. The latter keeps the envelope as the single source of browser attributes and gives the active Python and future Rust consumers the same explicit contract. The JavaScript templates now emit `path`, `secure` and `hostOnly`, with host-only derived from the absence of a leading dot on Playwright's domain. [Playwright documents the cookie fields and leading-dot convention](https://playwright.dev/docs/api/class-browsercontext).

Python inserts a standard-library `Cookie` into the curl_cffi session jar. Host-only cookies have the actual host as their storage domain and `domain_specified=False`; domain cookies retain domain scope. Both retain Path and Secure, including the secure and host-only rules for `__Secure-` and `__Host-`. A failed or cross-host cookie is skipped without a broad fallback. Legacy envelopes without `hostOnly` infer it from the existing domain string and retain their default root path and non-Secure state. Explicitly scoped envelopes require domain, path and Secure fields, preventing a partial new envelope from silently broadening scope. [curl_cffi's cookie implementation](https://curl-cffi.readthedocs.io/en/v0.16.1/_modules/curl_cffi/requests/cookies.html) maps the standard CookieJar's `domain_specified`, path and Secure attributes into its request cookie format.

Independent review found that suffix matching alone admitted a malformed `.co.uk` domain cookie for `shop.co.uk`. Python now rejects domain cookies whose domain is a public suffix using the bundled, offline [publicsuffixlist](https://github.com/ko-zu/psl) snapshot; the main package and sandbox image declare the dependency, and `uv.lock` pins the current 2026-12-04 release. Rust already uses `psl` and wreq's `cookies-psl` feature. Both injectors also reject repeated leading dots in a supplied domain. The Python test checks curl_cffi's actual `CurlMorsel.subdomains` conversion, since standard-library `CookieJar.add_cookie_header` does not model libcurl's host-only behavior.

Rust deserializes optional `hostOnly` metadata, preserving old envelope compatibility. Its Secure field is optional on input so it can reject an incomplete new envelope while still accepting old envelopes without that field. It omits Domain for host-only cookies, keeps Path and Secure, and rejects a mismatched host or invalid host prefix.

## Review correction: browser redirects

Independent review found a regression when a browser visit starts at `example.com` and ends at `www.example.com`: the Python bridge validated the browser's host-only cookie against the original host and discarded it. The new regression test ran against the previous head and failed with an empty cookie jar (four other focused cases passed). The bridge now keeps the original host's reusable session, validates cookies against the already checked final URL host, and stores each host-only cookie under its actual final host. An unrelated host cookie is still refused. Rust's session-pool API now separates the pool URL from the browser's visited URL for the same reason. The focused Python suite passes 5/5 and the sandbox-web suite passes 86/86 with one existing pytest configuration warning. A real Playwright redirect and remote WAF were not exercised.

## Local checks

The first hosted Python lint gate on the corrected head reported two
`basedpyright` errors in the new test: `SessionPool.get()` can return `None`.
The test now asserts the entry exists before checking its injected User-Agent.
The focused Python suite still passes 5/5, and a local basedpyright check of
that test reports zero errors and warnings. The hosted gate must rerun on the
revised head before merge.

| Check | Result |
| --- | --- |
| `node --check` on both Playwright templates | Passed |
| Python 3.13 sandbox-web suite with bundled-PSL package and curl_cffi installed | 85 passed; pytest-asyncio reported an existing fixture-loop-scope deprecation warning |
| Python 3.13 cookie-bridge suite without optional curl_cffi | 3 passed, 1 conditional curl-conversion test skipped; collection succeeds |
| `uv lock --check --offline` after adding the packaged PSL dependency | Passed; 196 packages resolved from the locked set |
| `uvx --from ruff==0.14.14 ruff check` and `ruff format --check` on both affected Python files | Passed |
| `cargo +1.100 fmt --manifest-path runtime/sandbox-web/Cargo.toml -- --check` | Passed |
| Shared-slot `cargo +1.100 test --manifest-path runtime/sandbox-web/Cargo.toml --locked --offline --all-targets` with two-job, no-incremental settings | 35 library, 5 learning, 4 session-pool and 9 transport tests passed |
| Shared-slot all-target test after the redirect correction, with the same toolchain and offline settings | 35 library, 5 learning, 5 session-pool and 9 transport tests passed (54 total) |
| Shared-slot `cargo +1.100 clippy --manifest-path runtime/sandbox-web/Cargo.toml --locked --offline --all-targets -- -D warnings` | Passed |
| Shared-slot Clippy after the redirect correction, Rust 1.100, offline and all targets with `-D warnings` | Passed |
| `git diff --check` | Passed |

The first Cargo attempt used the default rustc 1.89 and stopped at the crate's declared rustc 1.100 minimum before compilation. The `+1.100` run uses the installed required toolchain. The first full Rust run also exposed a test-only expectation that wreq retained a leading dot on stored Domain; wreq normalizes it away, so the assertion was corrected and the full crate passed. No live browser session, remote target, hosted CI, production Docker build or deployment is claimed here; the local tests exercise the cookie jar semantics and serialized contract.
