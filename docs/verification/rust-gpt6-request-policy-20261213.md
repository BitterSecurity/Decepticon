# Rust GPT-6 request policy verification

## Scope

The Python factory sends `openai/gpt-6-*` and `openai/gpt-6.1-*` aliases to
the Responses API without a temperature field. The Rust role model, per-run
override, and fallback paths all call `instantiate_openai_with_override`. The new check
requires that constructor to apply the same policy while leaving other aliases
and the caller's template unchanged.

The loopback HTTP check captures the actual request at `/v1/responses` and
requires the selected model name and absence of `temperature`. Its endpoint
deliberately returns HTTP 400 after capture. It checks request construction,
not provider acceptance or a completed agent turn.

## Local results

The first attempt to run the focused regression test on 2026-12-13 did not
compile. The shared build slot returned exit 75 because Windows C: had 4.7 GiB
free, below the user-selected 5 GiB admission. WSL had 768.9 GiB free. After
C: recovered, the test-only commit `07ce8d75` failed as intended:

```text
assertion failed: openai/gpt-6-luna
left: None
right: Some(true)
test result: FAILED. 0 passed; 1 failed
```

With the constructor fix restored, the `model_override::tests` suite passed
7/7. This includes the loopback `/v1/responses` request check. The full Rust
library suite passed: 426 passed, 0 failed, 15 ignored. Clippy with warnings
denied, Rustfmt, and `git diff --check` passed. A real provider run and a
Docker image have not been measured for this change.

The commands use Rust 1.100, the repository's shared Cargo target, and the
build slot:

```text
bash scripts/dev-rust.sh --focused test --locked --lib model_override::tests
bash scripts/dev-rust.sh test --locked --lib
bash scripts/dev-rust.sh --focused clippy --locked --lib --bin server -- -D warnings
cargo +1.100 fmt --all --manifest-path runtime/quantum-agent/Cargo.toml -- --check
git diff --check
```

The v3.0.0 parity gate still needs a real provider-backed CLI/TUI run and
representative route/profile comparisons. This request-policy change alone
does not complete issue #1262.
