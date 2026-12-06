# Rust sandbox web public-session defaults verification

Proposed fix for [#1245](https://github.com/BitterSecurity/Decepticon/issues/1245) in [#1246](https://github.com/BitterSecurity/Decepticon/pull/1246). Verified on 2026-12-06 against `main` commit `8ecd999e5197008ec87c7551b1f8aa0f99f28194`. This change is not merged, released or deployed.

## Behavior

`DECEPTICON_OPEN_WEB_SESSION=1` now makes the Rust sandbox web policy and HTTP pool default constructors disable private-address access and resolver fail-open, even if a managed session and the corresponding developer opt-ins are also present. The shared defaults still allow those opt-ins for engagement sessions without the public-web marker. The integration test runs each environment in a separate process to avoid concurrent test environment changes.

The active Python classifier already rejects `http://127.0.0.1/` under the combined markers. Its source probe returned `True (False, 'ip_blocked:127.0.0.1', None)`: the private-address default is true, but the classifier has a separate public-web guard. The Rust policy did not have that separate guard, so its shared defaults must close for public-web sessions.

## Local verification

- Before the fix, the new regression test failed **0/1** under the combined managed, public-web and opt-in markers with `assertion failed: !allow_private_default()`.
- After the fix and rebase, `cargo +1.100 test --locked --manifest-path runtime/sandbox-web/Cargo.toml --test public_web_defaults` passed **1/1**. The test checks both defaults and loopback classification for public-web and engagement sessions.
- `cargo +1.100 test --locked --manifest-path runtime/sandbox-web/Cargo.toml --all-targets` passed **98/98** (test groups: 41, 6, 4, 5, 3, 1, 5, 6, 1, 3, 3, 6, 5 and 9).
- `cargo +1.100 clippy --locked --manifest-path runtime/sandbox-web/Cargo.toml --all-targets -- -D warnings` passed. `cargo +1.100 fmt --all -- --check` and `git diff --check` passed.

Cargo tests and Clippy used `/home/catow/.local/bin/with-build-slot` and the available libclang bundle. No live network request or Docker build was needed for this environment-default fix.

## Limits

The Rust crate remains dormant: the active Python web command and OpenShell `/execute` path are unchanged. This fix does not add Rust CLI routing, DNS over HTTPS resolution, connection address pinning, or live OpenShell policy verification. Those transport controls remain prerequisites before public-web traffic can use the Rust HTTP path.
