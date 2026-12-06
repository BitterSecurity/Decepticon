# Rust sandbox web CLI route learning verification — 2026-12-06

Issue: [#1251](https://github.com/BitterSecurity/Decepticon/issues/1251). PR: [#1252](https://github.com/BitterSecurity/Decepticon/pull/1252).

## Scope

The standalone Rust `decepticon-sandbox-web` fetch and search commands now use
`LearningStore` through their shared fetch path. A caller workspace selects
`<workspace>/.scratch/web_learned.json`; an explicit `INSANE_LEARNED_PATH` can
select another path. `INSANE_LEARN=0`, `false`, or `no` disables the store. If
neither workspace nor explicit path exists, learning stays disabled so the CLI
does not write under the process home directory. Positive
`INSANE_LEARN_TTL_DAYS` and `INSANE_LEARN_MAX` values override the default
30-day TTL and 500-entry limit.

A saved curl route is promoted only when its impersonation identity and URL
transform occur in the bundled profile catalog and its referer strategy is one
of the Rust transport's supported values. On a successful probe or grid curl
attempt, the CLI records the route. A failed run with a valid promoted route
refreshes its timestamp or strikes it for `exhausted`, `challenge`, and
`blocked`; the existing store evicts after two strikes. Phase 0 successes do
not overwrite a curl route. Both commands keep the existing public-address
and redirect policy. The active Quantum Agent/OpenShell command and Docker
image still run Python.

## Local evidence

- `cargo +1.100 test --locked --manifest-path runtime/sandbox-web/Cargo.toml --test cli -q`: 6 passed. The real binary fetched a local HTTP endpoint twice in separate processes with an isolated workspace. The first request saved the `safari` probe. After the test changed the saved route to recognized `chrome`/`none`, the second request's trace showed that route promoted to the probe and persisted as a successful route. A fetch without a workspace left an isolated home directory free of learning files. Existing CLI cases still cover JSON, argument errors, managed session refusal, and public-address denial.
- `cargo +1.100 test --locked --manifest-path runtime/sandbox-web/Cargo.toml --all-targets --quiet`: 119 passed, 0 failed.
- `cargo +1.100 clippy --locked --manifest-path runtime/sandbox-web/Cargo.toml --all-targets -- -D warnings`: passed.
- `cargo +1.100 fmt --manifest-path runtime/sandbox-web/Cargo.toml --check` and `git diff --check`: passed.
- `PYTHONPATH=packages/decepticon python3 -m pytest -q packages/decepticon/tests/unit/sandbox_web/test_main.py`: 6 passed, with one warning about this environment's unrecognized `asyncio_mode` pytest setting.

Cargo test ran through `/home/catow/.local/bin/with-build-slot` with Rust
1.100. Local bindgen required the pre-existing extracted libclang at
`/dev/shm/decepticon-wreq-build-deps/usr/lib/llvm-18/lib` and GCC 13's
system-header directory passed through `BINDGEN_EXTRA_CLANG_ARGS`. The first
two focused attempts failed only at those build-environment prerequisites;
the same test suite then passed with both paths configured.

## Limits

The direct Python engine still has browser fallback; the preparatory Rust CLI
does not. No live OpenShell or Docker smoke is claimed. Explicit learning paths
are caller supplied and should be inside an approved workspace in managed use.
