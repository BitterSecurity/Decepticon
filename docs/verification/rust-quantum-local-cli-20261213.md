# Rust Quantum local CLI verification

Original source base: Decepticon OSS `57e6788cc10915cdccad9acf0f2129d212ef71b5`.
Current PR base: `b76905a7b7354edd855f0cbcbd277e386234c1d8`.
Task branch: `feat/quantum-local-cli`.

## Scope and choice

The binary lives in the existing `decepticon-quantum-runtime` crate. It reuses
the crate's HTTP and JSON dependencies and the already implemented read-only
operator endpoints. A separate crate would own no distinct domain state and
would add a package/release boundary. The CLI accepts only an explicit HTTP
loopback IP and port. It disables proxy and redirect handling, sets a 3-second
request deadline and caps each response at 64 KiB.

`protocol` parses schema version 1 and known capability names. `bundles`
requires advertised `bundle-inventory` before reading the inventory. Both
commands print only typed fields from the read-only server responses. They
do not check process identity, establish installation ownership, read a
session, or authorize execution. An embedding desktop client must still bind
its chosen server process and enforce its own authorization policy.

## Local measurements

- `bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime --bin quantum_local` exited 0. Four tests passed, zero failed. The tests covered the actual Quantum operator router on a loopback listener, unsupported schema, missing inventory capability and non-loopback argument rejection.
- `bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime --test quantum_local_cli` exited 0. Two tests passed, zero failed. The integration test launched the compiled CLI executable twice against a real Axum Quantum operator router and observed JSON protocol and bundle inventory output. A separate process invocation rejected a public DNS endpoint before network access.
- `cargo +1.100 fmt --all -- --check` exited 0. `bash scripts/dev-rust.sh --focused clippy -p decepticon-quantum-runtime --bin quantum_local --test quantum_local_cli -- -D warnings` exited 0 with no diagnostics.

These are local results. No GitHub Actions result, installed desktop package,
running engagement, or Rust session lifecycle validation is claimed here.

An independent reviewer checked commit `abebe1e6` against base `57e6788c`
at stable patch ID `68c029af3ca5b122ca94c174cb61ded75d6f1fa2` and returned
PASS+NOTES. The reviewer reran all six tests with the real CLI executable and
router, and directly observed rejection of a redirect, malformed response,
65,537-byte body and non-loopback endpoint. Their separate Clippy run was
cancelled before compilation while waiting for the shared build slot; the
author's Clippy run above exited 0. A narration-only module comment was
removed after the review; runtime behavior and tests are unchanged.

Before opening the PR, `main` added the safe shared Cargo cache fix in
PR #1329 and its history correction in #1330. This branch was rebased onto
`b76905a7` with the merged changelog entries preserved. Against the original
reviewed commit, the runtime/test diff is only the removed module comment.
On the rebased branch, the updated `scripts/dev-rust.sh --focused test -p
decepticon-quantum-runtime --bin quantum_local --test quantum_local_cli`
exited 0 with 4 unit and 2 spawned-binary tests passing. The matching focused
Clippy command with `-D warnings` exited 0, and Cargo format and diff checks
exited 0.

After PR #1332 merged as `bcac9651`, this PR merged that main commit without
rewriting its branch history. The only merge conflict was `CHAGELOG.md`; both
entries were kept and #1332 was marked merged. On the combined source,
`quantum_local` unit tests passed 4/4, spawned-binary tests passed 2/2, the
search checkpoint channel tests passed 3/3, and focused Clippy for the library,
binary, and integration test passed with warnings denied. Rustfmt passed.
