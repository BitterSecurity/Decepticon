# Host-side RoE gate · local verification

PR #1458 was merged into a task branch based on `f8dc838b39f83470e3d8d43ef135f276605ed444`, the latest `origin/main` at review time. The shared Python RoE gate now requires a configured ruleset with a nonempty `in_scope` list before live secret validation. It also turns malformed HTTP redirect locations into a structured refusal before another request. This protects the existing Python host-side research tools while Rust/Quantum replaces that host path; it does not change the Rust admission or OpenShell policy boundary.

The final branch also incorporates main `6b1bca5435982b158e96f1fddba5e3029bc9fc52`, including the independent benchmark renderer formatting repair (#1462). Following the merged changelog automation policy (#1357), this PR no longer edits `CHAGELOG.md`.

- `uv run --locked --group dev pytest -q packages/decepticon/tests/unit/research packages/decepticon-core/tests/test_roe_fail_closed.py`: 610 passed, 3 existing deprecation warnings. The new fixtures assert zero live validation calls for an out-of-scope-only RoE and zero second HTTP requests for a malformed redirect.
- `uv run --no-sync ruff check` on the changed Python files: passed.
- `uv run --no-sync ruff format --check` on the changed Python files: passed after formatting.
- `git diff --check`: passed.

TLS gate follow-up on the same PR: host research probes now use one verified
TLS context. The earlier `DECEPTICON_PROBE_VERIFY_TLS=false` setting is rejected
before an HTTP client is created; set the variable to a trusted PEM CA bundle
path for authorized targets using a private CA. The affected research and core
RoE suite passed with 619 tests and 3 existing deprecation warnings. New tests
verify that default and custom-CA contexts require peer certificates and
hostnames, and that insecure setting aliases refuse.

The installed `uv` printed an existing settings-discovery warning for `tool.uv.exclude-dependencies`, but installed the locked environment and ran the tests. No live external target or provider API was contacted; the network assertions use in-process mocks.

Final current-source checks after merging main: the research plus core RoE suite passed with 619 tests and 3 existing deprecation warnings. `make ci-lint` passed, with zero basedpyright errors and 1,037 existing warnings.

Final review found that a subdomain takeover probe could turn an RoE-refused
redirect into an HTTP-error signal and incorrectly report a medium-confidence
takeover. The refusal now exits the tool before confidence scoring. A mocked
GitHub Pages CNAME and HTTP redirect test confirms one in-scope request, no
second request to the refused destination, and a refusal result with no
`takeover_possible` claim. The final research plus core RoE suite passed with
620 tests and 3 existing deprecation warnings; Ruff check and format passed
on the changed Python files.

Final-head extension: the public `validate_credential()` helper now checks the same engagement RoE before constructing its HTTP client. An absent or empty scope raises `PermissionError`; the scanner maps a concurrent refusal to `unvalidated`. The direct-helper regression uses a mocked transport and asserts zero requests. `test_secret_scanner.py`: 33 passed, 3 existing deprecation warnings.
