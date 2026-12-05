# Rust sandbox web transport verification

Source baseline: Decepticon OSS `6b15092d`,
`packages/decepticon/decepticon_sandbox/web/transport.py`. This proposed Rust
transport lives in `runtime/sandbox-web/src/transport.rs`. The active sandbox
image still runs the Python engine.

The Python transport combines session pooling, HTTP requests and redirect
checks. The Rust design keeps a small `HttpGet` interface between the checked
redirect loop and the concrete client. This lets the loop run against recorded
responses without network access and lets one loopback test exercise the real
client. A single pool type around all three concerns would make redirect
policy depend on cookie state and client construction. The HTTP client uses
[wreq 0.16.5](https://docs.rs/crate/wreq/0.16.5) and
[wreq-util 0.2.1](https://docs.rs/crate/wreq-util/0.2.1), both Apache-2.0 and
compatible with Rust 1.100. Browser family names map to pinned profiles.

The Rust client disables automatic redirects. `fetch_following` parses each
URL with the same `url` crate used for the request, then checks that canonical
URL before sending it. This prevents an authority mismatch for inputs such as
`http://127.0.0.1\@example.com/`. It checks the initial URL and every redirect
target before sending the next request. It
checks a scope predicate when the caller supplies one. The search provider
path can omit that predicate; the fetch path must pass its RoE evaluator. In
an OpenShell managed session, the admitted network policy remains the
connection authority. With the default unmanaged configuration, the wreq
client rejects private address literals, its DNS resolver rejects private and
reserved answers at connection time, and it disables system proxies. A second DNS answer cannot bypass the preflight
check. Explicit private-address
mode is for OpenShell managed sessions or local tests.

Direct calls to Python `SessionPool._fetch_following` with a fake response and
fixed URL recorded these results:

| Input | Python result | Rust check |
| --- | --- | --- |
| 302 to `http://127.0.0.1/private` | One request, then `ssrf_redirect_blocked:ip_blocked:127.0.0.1` | `refuses_private_redirect_before_second_request` |
| 302 to `/next`, redirect limit 0 | One request, then `too_many_redirects` | `redirect_limit_and_missing_location_match_python_transport` |
| 302 without `Location` | Return the 302 response after one request | `redirect_limit_and_missing_location_match_python_transport` |

The Rust tests also cover an empty `Location`, an out-of-scope redirect, parser
agreement for backslash URLs, a real loopback 302 to 200 exchange with a reused
cookie, and blocked loopback DNS and IP-literal destinations in unmanaged
mode. A direct resolver test checks the DNS rejection reason; client tests
check that no loopback connection was accepted. The per-hop scope
rejection is stricter than the
current Python `SessionPool`, which relies on the initial fetch check and the
OpenShell network policy.

Local gate on 2026-12-05:

- `cargo +1.100 fmt --manifest-path runtime/sandbox-web/Cargo.toml --check` passed.
- `bash /home/catow/.local/bin/with-build-slot cargo +1.100 test --locked --manifest-path runtime/sandbox-web/Cargo.toml --all-targets` passed: 32 library tests, five learning tests and nine transport tests.
- `bash /home/catow/.local/bin/with-build-slot cargo +1.100 clippy --locked --manifest-path runtime/sandbox-web/Cargo.toml --all-targets -- -D warnings` passed.
- `git diff --check` passed.

The local WSL host lacks an installed `libclang.so`, which wreq's BoringSSL
binding generator needs. For this gate, Ubuntu `libclang1-18` and `libllvm18`
were extracted to `/dev/shm`, and `LIBCLANG_PATH`, `LD_LIBRARY_PATH` and
`BINDGEN_EXTRA_CLANG_ARGS` were set only for the build process. The final Rust
Docker builder needs those development headers. No system package was changed.

This module does not yet port the Python per-host session pool, root warmup,
browser-to-HTTP cookie injection or the fetch chain and browser fallback. It
is not wired into the sandbox image. No live target fetch or one-click Docker
installation is qualified by these tests. The pinned wreq browser profiles
have not been compared with curl_cffi's network fingerprints or success rates
on approved real targets.
