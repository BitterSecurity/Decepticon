# Rust sandbox web public address verification

Proposed fix for [#1247](https://github.com/BitterSecurity/Decepticon/issues/1247); PR link pending. Based on `main` commit `9121816d87673a56a78094fee0bd320ccc62a1bc`. This change is not merged, released or deployed.

## Behavior

The dormant Rust sandbox web transport uses Cloudflare's fixed HTTPS DNS-over-HTTPS endpoint for managed public-web sessions. It disables proxies and redirects for that query, asks for A records, and refuses non-success, truncated, malformed, empty or non-public A answers. Unmanaged public-web sessions use system DNS and refuse any private or reserved answer, including AAAA results, before selecting one public IPv4 address. The selected address is returned directly to wreq's custom DNS resolver for the target connection; wreq retains the original URL host for HTTP and TLS. Public requests also disable proxy use, reject `.localhost` and noncanonical IP literals, and check each redirect destination separately. Engagement sessions keep their existing private-address opt-in and system resolver behavior.

The public `SafetyPolicy` precheck does not perform a second DNS lookup for hostnames. It rejects unsafe URL forms, while the transport resolver owns DNS validation and provides the connection address. `fetch_following` refuses a public policy paired with a getter that lacks this DNS guard, including a private-mode client cached in `SessionPool`; warmup refuses the same mismatch before marking a session warmed. A direct `WreqHttpGet::get` also refuses a client captured before the public marker was enabled. The pool checks the original URL before canonicalization so a noncanonical numeric IP cannot be normalized into an allowed address. This avoids a different DNS answer between precheck and connection. The active Python classifier, CLI command and OpenShell `/execute` path are unchanged.

## Local verification

- Before the mode guard, a focused public-policy/permissive-pool regression failed **0/1**: it reached the network path and returned `Network("...Connect")` instead of the expected `SsrfBlocked("public_web_transport_unvalidated")`.
- Before the direct-client guard, the isolated stale-client regression also failed **0/1**: a client created in private mode tried to connect after the public marker changed, instead of returning `public_web_transport_unvalidated`.
- `cargo +1.100 test --locked --manifest-path runtime/sandbox-web/Cargo.toml --all-targets -q` passed **107/107** with ordinary environment settings and **107/107** with both managed and public-web markers set. Engagement-only loopback fixtures run in an isolated subprocess with the public marker cleared, so both modes are exercised without process-global environment races.
- DoH tests use a local HTTP fixture to check the request shape and returned address. They do not depend on a live DoH service. Parser tests reject invalid and private answers; transport tests check mixed-case noncanonical redirects before a second request, reject direct public-policy/private-client pairing and stale private-mode clients, and refuse loopback through the explicit public-web constructor. Session-pool tests reject cached private clients and raw noncanonical numeric hosts before any request.
- `cargo +1.100 clippy --locked --manifest-path runtime/sandbox-web/Cargo.toml --all-targets -- -D warnings`, `cargo +1.100 fmt --manifest-path runtime/sandbox-web/Cargo.toml --all -- --check`, and `git diff --check` passed. Cargo checks used the shared build-slot coordinator and local libclang bundle.

## Limits

This change does not activate the Rust web command or replace the Python path. It does not prove the managed OpenShell network policy permits the fixed DoH endpoint, nor does it exercise a live TLS request to an external target through that sandbox. Those checks remain necessary before Rust public-web cutover.
