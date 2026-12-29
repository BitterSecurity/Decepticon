# Finding reporter telemetry review, 2026-12-29 KST

PR #2110 was reviewed against Decepticon main `64b1e9af`, then merged with main `7989884b` after resolving the changelog conflict. This is source review evidence, not a deployed gateway or released client.

## Privacy and Work pin

The original `finding_key` mixed the transmitted install and session IDs with a low-cardinality `FIND-NNN` reference in an unkeyed SHA-256 digest. A receiver could enumerate references. Python and Rust now use HMAC-SHA256 with a 32-byte secret kept at `DECEPTICON_HOME/telemetry/finding_key_secret` (mode 0600 on Unix). They omit the key when that file cannot be loaded securely. Unix read paths reject symbolic links; Windows read paths follow the platform defaults and require separate privacy review. The secret never enters the envelope. Losing the file changes the key and loses continuity. Without a key, the sinks also cannot suppress repeated emissions.

The original PR modified `runtime/quantum-agent/src/verification.rs`, which is in the pinned Work graph inventory. This branch restores its exact main bytes (SHA-256 `743bf740393d5661837d5787fdc3dca4d663edc022f0cb32cdcf051e92154eb7`). A separate telemetry sink method accepts a local identity for reporter, KG, and bounty paths. The existing Work workspace verifier still emits `finding.created` without `finding_key`; no Work pin is changed or aliased. Distinct-key analytics must exclude unkeyed events and cannot claim all findings.

## Local verification

- Python Ruff check and format: passed for affected telemetry and finding quality files.
- Python telemetry plus finding quality tests: 126 passed; one pre-existing Pydantic serializer warning.
- Rust `scripts/dev-rust.sh --focused +1.100 check --locked --all-targets`: passed.
- Gateway `npm run typecheck` and `npm test`: passed, 95 tests.
- Rust `scripts/dev-rust.sh --focused +1.100 fmt --all -- --check`: passed.
- Rust telemetry tests: stopped during first full test-binary compilation when workspace disk free space fell to 2.5 GB (exit 130), before tests ran. After the `NOFOLLOW` file-read change, `scripts/dev-rust.sh --focused +1.100 check --locked --lib` passed. No shared Cargo cache was removed.
- The earlier exact product head `b680a26f` passed hosted [CI 52384185998](https://github.com/BitterSecurity/Decepticon/actions/runs/52384185998), including Rust tests and Clippy, Python, gateway, and required aggregate. Hosted verification for the main-merge head is still pending.

## Deployment boundary

The deployed gateway's current strict schema would reject a batch containing the new `finding_key`. Deploy and verify the gateway schema before any client release. No gateway deployment, client release, or PostHog cohort verification was done here. PR #2108's observed-zero acceptance criterion remains open.
