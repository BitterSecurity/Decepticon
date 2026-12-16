# Rust engagement scope normalization, 2026-12-15

This change adds `engagement::scope::normalize_scope` to the experimental Rust
Quantum runtime. It turns operator target and exclusion inputs into ordered
machine-scope patterns and reports dropped patterns. It does not write
`plan/roe.json`, approve an engagement, change Go launcher behavior, or create
an OpenShell sandbox. The proposed desktop flow is described in [design PR
#1375](https://github.com/BitterSecurity/Decepticon/pull/1375).

The Rust test reads the existing 12-case
`packages/decepticon-core/tests/testdata/roe-target-vectors.json` file. It
checks the expected in-scope, out-of-scope and dropped lists. Separate tests
check empty and non-ASCII input and URL versus bare IPv6 deduplication.

On 2026-12-16, PR #1376 was refreshed against `origin/main`
`58e84a9e9dc95952967e55d17a0b477c3c56263b`. The stale agent policy and
hand-edited `CHAGELOG.md` diff were removed; current main's generated-history
policy is preserved. The functional Rust source is unchanged.

## Local results

| Command | Result |
| --- | --- |
| `bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime engagement::scope --lib` | 3 passed, 0 failed. |
| `bash scripts/dev-rust.sh --focused clippy -p decepticon-quantum-runtime --lib -- -D warnings` | Passed. |
| `go test ./internal/engagement` from `clients/launcher` | Passed. |
| `uv run pytest tests/test_roe_builder.py -q` from `packages/decepticon-core` | 29 passed, 1 environment warning for an unknown `asyncio_mode` pytest option. |
| `git diff --check` | Passed before commit. |

## Refreshed exact-source results

| Command | Result |
| --- | --- |
| `bash scripts/dev-rust.sh --focused check -p decepticon-quantum-runtime` | Passed using the shared build slot. |
| `bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime engagement::scope --lib --quiet` | 3 passed, 461 filtered. |
| `bash scripts/dev-rust.sh clippy -p decepticon-quantum-runtime --lib -- -D warnings` | Passed using the shared build slot. |
| `go test -count=1 ./internal/engagement` from `clients/launcher` | Passed without the Go test cache. |
| `uv run --locked --group dev pytest -q packages/decepticon-core/tests/test_roe_builder.py` | 29 passed. |
| `cargo fmt --manifest-path runtime/quantum-agent/Cargo.toml --check` and `git diff --check origin/main...HEAD` | Passed. |

After the RoE fail-closed change (#1458) merged, this branch incorporated
current main `30b09daef5313bb98623d89965c5d8a6335b9aaa`. The exact combined
source was checked again: the three Rust scope tests passed (461 filtered),
the uncached Go engagement test passed, the Python RoE builder suite passed
29 tests, and Rust Clippy `--lib -- -D warnings` passed. The branch has no
`AGENTS.md` or `CHAGELOG.md` diff against main.

The local `uv` version also warned that it could not parse the repository's
`exclude-dependencies` setting; it still ran the selected tests. These checks
prove the listed normalization cases. The Rust function is not yet called by
the desktop, CLI or TUI, and they do not prove RoE format compatibility, user
approval, runtime admission or live sandbox isolation. Those remain separate
implementation and verification units.
