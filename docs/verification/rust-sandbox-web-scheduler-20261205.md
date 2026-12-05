# Rust sandbox web curl scheduler verification

Source: `packages/decepticon/decepticon_sandbox/web/fetch_chain.py` `_fetch_core`
at the stacked base. This unit covers the curl probe and grid with Phase 0 and
Playwright disabled; neither fallback is represented as executed.

## Shape decision

Two shapes were considered before implementation:

1. Make `SessionPool` own the plan, counters and trace. This couples scheduling
   to one transport and makes a mock response comparison difficult.
2. Make a scheduler own `ReportProgress`, accept an async curl client callback,
   and return a typed `GridOutcome`. The callback supplies response data or a
   transport error. It can later call `SessionPool::request` and `warmup`.

Shape 2 was chosen. The scheduler owns one state record for trace, budget,
detected profile and response precedence. The client must preserve per-hop
scope and SSRF checks, as `SessionPool` already does. The scheduler also gates
entry and transformed candidate URLs before callback dispatch. Warmup passes
the original deep URL to match `SessionPool::warmup`, uses the probe identity,
is outside curl-attempt and trace counts, and remains optional.

## Source comparison

`runtime/sandbox-web/tests/generate_scheduler_fixtures.py` imports the actual
Python `_fetch_core` and replaces only the network probe and unavailable
session-pool import with deterministic mocks. It disables Phase 0, Playwright
and jitter. Its checked-in JSON fixture records the full result dictionary,
content and dispatched curl requests. The Rust integration test compares each
field and trace row apart from elapsed wall time. Fifteen cases cover probe
success before any budget check, zero budget, entry RoE refusal, transformed
scope skips, grid success, suspect response precedence, probe and grid terminal
responses, missing responses, SSRF redirect error, learned route priority plus
user hints, a zero-candidate plan, and a mixed-case explicit-port Referer. A separate Rust test checks
the optional warmup callback's original URL, identity, timeout and exclusion
from the attempt count. Referer retains Python `urlsplit` authority spelling;
the session pool computes the warmup root from the original URL.

The callback is deliberately an interface, not a direct `SessionPool` adapter.
The future command wrapper must supply the managed sandbox policy and enforce
redirect safety in its adapter. `GridOutcome::browser_allowed` carries the
curl-tier continuation decision; the scheduler never executes a browser. The
active Python command and Docker image are unchanged. No live network, WAF,
browser, Phase 0 or full command-envelope behavior is claimed here.

## Local verification, 2026-12-05

- `PYTHONPATH=packages/decepticon python3 runtime/sandbox-web/tests/generate_scheduler_fixtures.py`
  generated 15 cases. Re-evaluation was byte-identical to the checked-in JSON.
- Shared-slot `cargo +1.100 test --locked --offline --manifest-path
  runtime/sandbox-web/Cargo.toml --all-targets` passed: 60 tests, zero failures
  across the library and six integration binaries before the warmup callback
  contract correction.
- After that correction, shared-slot `cargo +1.100 test --locked --offline
  --manifest-path runtime/sandbox-web/Cargo.toml --test scheduler` passed both
  scheduler tests. The warmup test now requires the original deep URL, matching
  `SessionPool::warmup`'s input contract.
- Shared-slot `cargo +1.100 clippy --locked --offline --manifest-path
  runtime/sandbox-web/Cargo.toml --all-targets -- -D warnings` passed.
- `cargo +1.100 fmt --manifest-path runtime/sandbox-web/Cargo.toml --check`
  and `git diff --check` passed.

The Cargo run reused the existing stacked-task target directory. Bindgen used
the existing `/dev/shm` libclang/LLVM bundle and the installed GCC include
path. An initial invocation omitted the LLVM loader directory; a later
compile caught a temporary borrow in the root helper. Clippy then flagged an
oversized helper signature. All were corrected, and the full test and Clippy
gates passed. The focused scheduler test and all-target Clippy passed again
after the independent review correction.

## Latest-main acceptance, 2026-12-06

The branch was rebased onto merged `main` at
`8e4415b1d717ecbe18789709a2c5f4df6d1c34ed`. The implementation diff,
excluding the shared changelog and README, remained byte-identical to the
original PR diff (SHA-256
`8bd86095c0e46a73eeff678e9e37d7d5be1f0d56806fab4f37c9ae1b5ad14d88`).
The independent latest-base review passed with documentation notes, which were
corrected here. The Python source fixture regenerated all 15 cases byte for
byte (SHA-256
`eec6181a815b82fe30efd667206376015e0fa321fdfeea6a5c6b324e5f96fed4`).
Shared-slot `cargo +1.100 test --locked --offline --manifest-path
runtime/sandbox-web/Cargo.toml --all-targets` passed 61 tests with no failures.
Shared-slot `cargo +1.100 clippy --locked --offline --manifest-path
runtime/sandbox-web/Cargo.toml --all-targets -- -D warnings` passed. The Rust
formatter check and `git diff --check` passed.
This acceptance uses deterministic fixtures and local Rust tests; it does not
claim live network or active Python command execution.
