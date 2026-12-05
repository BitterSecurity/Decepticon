# Rust Phase 0 HTTP adapter verification

This unit connects the standalone Rust Phase 0 route decisions to the existing
Rust `SessionPool` for future use in an admitted OpenShell sandbox. The active
OpenShell `/execute` command still uses Python.

## Shape and boundary

The Phase 0 callback could create another `wreq` client and implement its own
redirect loop, or borrow the existing `SessionPool` and `SafetyPolicy`. The
pooled adapter was chosen. It shares browser-profile sessions and places RoE
and SSRF checks on each request and redirect in the existing transport. It
passes the route's profile, timeout and headers through `RequestSpec` without
adding a second policy layer. The shared transport error formatter retains
distinct initial and redirected RoE/SSRF refusals.

The Python `_cffi_get` checks the first Phase 0 URL before `curl_cffi` follows
redirects. The Rust pool checks every redirect before following it. Python's
router records the `_PhaseBlocked` exception name for first-URL refusals;
Rust's HTTP adapter records `roe_*` or `ssrf_*` diagnostic strings for its
transport refusals. These are intentional safety and diagnostic differences.
The fetched response still uses the transport's lossy UTF-8 body decoder, so
this adapter does not establish charset parity with Python `curl_cffi`.

A Phase 0 refusal used to live only in `Attempt.reasons`, which the Rust
browser-eligibility check did not read. The fetch-tier composition now retains
the note and also records known `_PhaseBlocked`/RoE/SSRF refusals as
`Attempt.error`. It disables browser eligibility after adding those attempts
to the grid trace; result-level browser suggestions and the R7 browser summary
are also suppressed. The original in-scope URL may still be attempted by the
generic grid. A successful grid result remains a success.

The HTTP-only adapter reports yt-dlp as explicitly unavailable. It does not
launch a subprocess, claim the binary is missing, or create a new network
path. A future yt-dlp adapter must keep the admitted sandbox network policy
for every downstream request.

## Local verification

The focused integration tests use a real loopback HTTP listener and an
explicit test policy that permits private addresses. They check Phase 0
headers and UTF-8 response text on the wire, an allowed redirect, separate
RoE and SSRF redirect refusals before a second request, and an initial scope
refusal before session creation. A fetch-tier regression checks that a Phase 0
refusal remains in the trace while the original URL can enter the grid without
producing browser retry advice.

The focused gate passed on 2026-12-05 with Rust 1.100 and the shared build
slot. `cargo +1.100 test --locked --test pooled_phase0 --test fetch_tiers`
passed 4/4 local HTTP cases and 4/4 fetch-tier cases. The build reused the
existing sandbox-web Cargo target directory. The default Rust 1.89 attempt
stopped before compilation because the crate requires 1.100. The first Rust
1.100 native attempt lacked the extracted libclang environment; a later
attempt found libclang but needed GCC's `stddef.h` include path. The passing
run used the existing `/dev/shm/decepticon-wreq-build-deps` libraries with
`LIBCLANG_PATH`, `LD_LIBRARY_PATH` and
`BINDGEN_EXTRA_CLANG_ARGS=-I/usr/lib/gcc/x86_64-linux-gnu/13/include -I/usr/include/x86_64-linux-gnu`.

`cargo +1.100 test --locked --all-targets` passed 77/77 crate tests with the
same environment and target. `cargo +1.100 clippy --locked --all-targets -- -D warnings`
passed. `cargo +1.100 fmt --all -- --check` and `git diff --check`
passed. The target was 4.7 GiB after these checks and C: had 6.1 GiB free.
No external site, Playwright path, full Docker image, active OpenShell command,
public Quantum package build or yt-dlp subprocess is part of this unit's
verification.

## Latest-main acceptance, 2026-12-06

The four PR commits were replayed onto merged `main` at
`9486f2ec8e8fc9c0be1c113d277e00a62598f341`. The implementation patch
under `runtime/sandbox-web/src` and `runtime/sandbox-web/tests` remained
byte-identical after removing Git's blob-index lines from the diff (SHA-256
`01b977e37cfb844ddb1a172ce25a56e14fdce6aec7f59879b1b4d83a5ac48bcb`).
The active Python command, external network, full Docker image and yt-dlp
remain outside this adapter's acceptance run.
An independent review of the rebased source passed. The new base's cookie
injection API change does not affect `SessionPool::request`, which this adapter
uses. The optional scope predicate permits a future general `web_fetch` route
without engagement RoE, but the tool and OpenShell execution boundary must
enforce that separation when connected.
Shared-slot Rust 1.100 all-target tests passed 78/78 on this latest base,
including the four local HTTP adapter cases.
Shared-slot all-target Clippy passed with `-D warnings`; Rust formatting and
`git diff --check` passed.
