# Rust pooled fetch-tier entry point verification

The standalone Rust web crate now has one entry point that supplies the
existing Phase 0 HTTP and curl-grid clients from the same `SessionPool` and
`SafetyPolicy`. `run_pooled_fetch_tiers` calls the previously verified
`run_phase0_then_grid` ordering. It does not add another HTTP client, redirect
policy or network route.

## Boundary

Both clients receive the same optional RoE predicate and maximum redirect
count. `SessionPool::request` checks the initial URL and each redirect before
sending the next request. An entry RoE refusal exits before either client
creates a session. Phase 0 HTTP errors remain in the ordered trace. A safety
refusal suppresses later browser retry advice.

The active OpenShell `/execute` command still runs Python. This entry point
does not run yt-dlp or Playwright. The HTTP-only Phase 0 adapter returns an
explicit yt-dlp unavailable error; the generic curl grid can still process
the original in-scope URL. No real platform host or admitted OpenShell sandbox
was contacted in this unit.

## Local verification

The focused `pooled_grid` integration suite passed five tests on 2026-12-05
with Rust 1.100 and the shared build slot. Two added tests check an
unrecognized host against a real loopback HTTP listener and an entry RoE
refusal before session creation. The other three existing cases cover warmup,
cookie reuse, response bytes, WAF detection and refused redirect targets.
The earlier `fetch_tiers` source-derived cases cover Phase 0 before grid
ordering with injected clients. The earlier `pooled_phase0` loopback cases
cover its actual HTTP headers and redirect checks. This unit does not claim
a live platform-host route.

The test reused
`/home/catow/GIT/decepticon-sandbox-web-cookie-scope/runtime/sandbox-web/target`
and the existing `/dev/shm/decepticon-wreq-build-deps` libclang bundle. The
build environment set `LIBCLANG_PATH`, `LD_LIBRARY_PATH` and
`BINDGEN_EXTRA_CLANG_ARGS=-I/usr/lib/gcc/x86_64-linux-gnu/13/include -I/usr/include/x86_64-linux-gnu`.
The full `cargo +1.100 test --locked --all-targets` crate gate passed. The
`cargo +1.100 clippy --locked --all-targets -- -D warnings`,
`cargo +1.100 fmt --manifest-path runtime/sandbox-web/Cargo.toml --all -- --check`
and `git diff --check` gates also passed. The reused target was 4.7 GiB and
C: had 5.5 GiB free after verification. No full Docker image or active
OpenShell command was tested.

## Latest-main acceptance, 2026-12-06

The three PR commits were replayed onto merged `main` at
`4c10656f43d0dfb153f48792733aaf74284c5b68`. The implementation patch
under `runtime/sandbox-web/src` and `runtime/sandbox-web/tests` remained
byte-identical after removing Git's blob-index lines from the diff (SHA-256
`ea03f742dc8ac2f61996484b8eaa258d8b4bbb62bd61ab91ec0e3d9a996d945b`).
Only local loopback and deterministic source fixtures are covered. The active
Python command, external network and full Docker image remain outside this
unit's acceptance run.
An independent review of the rebased source passed. The new base's cookie
injection API does not interact with this entry point. Both Rust clients use
the same session pool, safety policy, optional scope predicate and redirect
limit. A future general `web_fetch` route can omit the engagement-scope
predicate, but the active tool and OpenShell boundary still need that change.
Shared-slot Rust 1.100 all-target tests passed 80/80 on this latest base,
including five pooled-grid integration cases. Shared-slot all-target Clippy
passed with `-D warnings`; Rust formatting and `git diff --check` passed.
