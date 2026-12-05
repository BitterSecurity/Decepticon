# Sandbox web policy core (Rust)

This standalone crate ports the generic policy and parsing parts of
`decepticon_sandbox.web`. It has no network client or process entry point.
Its functions operate on caller-provided URLs, response data, DNS answers and
the bundled WAF profile catalog. The OSS application remains local-only.

| Module | Responsibility |
| --- | --- |
| `url_transforms` | Ordered desktop/mobile URL variants and de-duplication |
| `safety` | URL, DNS, SSRF and redirect policy, including OpenShell-managed mode |
| `waf_detector` | Generic WAF signal matching against the bundled YAML catalog |
| `providers` | Closed DuckDuckGo search provider and HTML result parsing |
| `validators` | Status, challenge, JSON, selector and content-size verdicts |
| `learning` | Per-host route history, expiry, failure strikes and bounded JSON storage |

From the repository root, with Rust 1.100 installed:

```sh
cargo +1.100 test --locked --manifest-path runtime/sandbox-web/Cargo.toml --all-targets
cargo +1.100 clippy --locked --manifest-path runtime/sandbox-web/Cargo.toml --all-targets -- -D warnings
cargo +1.100 fmt --manifest-path runtime/sandbox-web/Cargo.toml --check
```

The current sandbox image still executes the Python web engine. Integrating
this library requires a Rust fetch transport and command envelope, per-hop RoE
and redirect checks, and the browser fallback before removing Python code or
image dependencies. Host tools must keep using the approved OpenShell sandbox
route. The learning store loads the file on each operation, matching the Python
subprocess lifecycle. The caller must supply a path inside its approved
workspace. See the [policy core verification](../../docs/verification/rust-sandbox-web-core-20261205.md)
and [learning store verification](../../docs/verification/rust-sandbox-web-learning-20261205.md).
