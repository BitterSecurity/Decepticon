# Rust sandbox web CLI verification — 2026-12-06

Issue: [#1249](https://github.com/BitterSecurity/Decepticon/issues/1249). PR: [#1250](https://github.com/BitterSecurity/Decepticon/pull/1250).

## Scope and behavior

The standalone `decepticon-sandbox-web` binary parses `fetch` and `search` with
common options after the subcommand. It invokes the existing guarded
`SessionPool`/`SafetyPolicy`/`ProfileCatalog` and the pooled Phase 0 or curl
grid; both commands reuse one fetch helper. `search_envelope` validates the
provider before it invokes that helper. Public web operations do not load an
engagement RoE. A managed non-public OpenShell session exits 2 before any
network request. Public OpenShell sessions use the existing public-address
policy, which validates redirect hops and pins resolved addresses.

The command emits a single JSON envelope and exits 0 for success or 1 for a
fetch/search failure. Argument or managed-session errors exit 2 on stderr.
`--no-playwright` and `--json` are accepted for syntax compatibility. The Rust
command has no browser fallback and always emits JSON. The Rust command does
not currently connect the route-learning store. Timeout is limited to 1–300
seconds and attempts to 1–1000 to keep the CLI finite and signed conversions
safe. These limits differ from Python's unrestricted integer parsing.

## Local evidence

- `cargo +1.100 test --locked --manifest-path runtime/sandbox-web/Cargo.toml --test cli`: 5 passed. A real binary fetched local HTTP JSON and returned exit 0 with one executed attempt; invalid provider JSON returned exit 1; managed engagement sessions and invalid arguments returned exit 2; a managed public-web session rejected a private destination with an SSRF error.
- `cargo +1.100 test --locked --manifest-path runtime/sandbox-web/Cargo.toml --all-targets --quiet`: 118 passed, 0 failed.
- `cargo +1.100 clippy --locked --manifest-path runtime/sandbox-web/Cargo.toml --all-targets -- -D warnings`: passed.
- `cargo +1.100 fmt --manifest-path runtime/sandbox-web/Cargo.toml --check`: passed after formatting.
- `PYTHONPATH=packages/decepticon python3 -m pytest -q packages/decepticon/tests/unit/sandbox_web/test_main.py`: 6 passed, with one environment warning for an unrecognized `asyncio_mode` pytest setting. Direct Python invalid-provider invocation returned the same JSON error and exit 1 as the Rust command.

Cargo commands ran through `/home/catow/.local/bin/with-build-slot` with the
local Rust 1.100 toolchain and libclang build environment. Clap 4.6.10 is
pinned in `Cargo.toml` and `Cargo.lock`; its declared MSRV is Rust 1.85.

The direct Python local HTTP fetch baseline could not run in this checkout:
importing its transport raised `ModuleNotFoundError: publicsuffixlist`. The
Python CLI source and focused tests provide the argument and envelope
comparison; the Rust binary test supplies the actual local HTTP evidence.
The `rust-anything` scaffold gate is for a generated port with recorded cases
and an approved CLI specification. This task wires already ported Rust modules
into an unactivated binary, so it uses the repository's Python source tests
and direct Rust binary integration tests instead of creating a second
scaffold or claiming the whole Python app is ported.

The active Quantum Agent OpenShell command and sandbox image still use Python.
No Docker/OpenShell end-to-end run, browser fallback, learned-route integration,
OSS release or deployment is claimed by this preparatory CLI change.
