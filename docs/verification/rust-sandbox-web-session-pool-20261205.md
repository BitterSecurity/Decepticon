# Rust sandbox web session pool verification

Source baseline: Decepticon OSS `6b15092d`,
`packages/decepticon/decepticon_sandbox/web/transport.py`. This stacked
Rust unit lives in `runtime/sandbox-web/src/session_pool.rs` and extends
`transport.rs`. The active sandbox image still runs Python.

The pool owns one browser-profile HTTP client and cookie jar per
`(lowercase host, profile)` key. It marks root warmup before making a request,
so concurrent calls cannot send duplicate warmups. It keeps the client's
cookies and connection state for later deep requests. Browser cookies are
added as typed cookies; a missing path defaults to `/` as in Python, and an
unrelated domain or public suffix is rejected before the jar sees it.
`__Secure-` and `__Host-` cookies retain Secure semantics, and
`__Host-` cookies stay host-only with path `/` even when the browser envelope
omits those attributes, matching
[curl_cffi's cookie setter](https://curl-cffi.readthedocs.io/en/v0.16.1/_modules/curl_cffi/requests/cookies.html).
The
caller supplies the same address policy and
optional RoE predicate used by the checked redirect transport. A blocked
initial request does not create a pool entry. A blocked root is marked
warmed without a network request. Requests retain the Python transport's
default Accept and Korean/English Accept-Language headers, plus an optional
Referer and caller header overrides.

The Python source was run locally with a fake session and
`INSANE_ALLOW_PRIVATE=1`. The recorded sequence produced
`warmup=True`, second warmup `False`, cookie injection `True`, statistics
`{sessions: 1, warmed: 1, requests: 1}`, injected User-Agent
`browser-agent`, and zeroed statistics after reset. Rust tests cover the
same one-time warmup and reset behavior, plus a real local HTTP exchange
where the warmup cookie reaches a deep request and an injected browser cookie
from that deep URL reaches a sibling path on the same profile. A blocked
warmup and unrelated cookie domain
are tested separately.

Local gate on 2026-12-05:

- Rust 1.100 format and `git diff --check`: passed.
- Shared-slot `cargo test --locked --offline --all-targets`: passed, with
  33 library tests, five learning tests, four session pool tests and nine
  transport tests.
- Shared-slot `cargo clippy --locked --offline --all-targets -- -D warnings`:
  passed.

The WSL host needs `libclang.so` for wreq's BoringSSL binding generator.
The gate uses temporary Ubuntu libclang/LLVM files extracted under
`/dev/shm`, with process-local build environment variables. No system
package is installed.

The pool is not wired into the sandbox command or Docker image. The Rust
fetch chain, browser fallback and command envelope remain. Its browser
profiles have not been compared with curl_cffi fingerprints or success rates
on approved live targets. The current browser envelopes omit cookie path,
Secure and host-only scope. Both the Python bridge and this parity port can
broaden a path-scoped or host-only browser cookie when those fields are
missing. The browser envelope and Rust bridge must preserve the original
cookie scope before they replace the active path. No user data migration or OSS
release occurs.
