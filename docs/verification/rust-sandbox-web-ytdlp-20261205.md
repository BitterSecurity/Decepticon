# Rust sandbox web yt-dlp adapter verification

Proposed PR: [#1234](https://github.com/BitterSecurity/Decepticon/pull/1234), based on `main` after merged [#1233](https://github.com/BitterSecurity/Decepticon/pull/1233). This change has not been merged, released or deployed.

## Source behavior and boundary

Python `decepticon_sandbox.web.phase0._youtube` checks the supplied RoE predicate and SSRF classifier before invoking `yt-dlp --dump-json --skip-download <url>`. It gives the process at least 60 seconds, captures text output, treats exit code zero with JSON-shaped stdout as success, and records missing binary and timeout errors. The existing Rust `phase0` route already reproduces those decisions with source-generated cases; its pooled client previously returned an unavailable error for every yt-dlp request.

The new pooled adapter applies the same entry checks before process creation. It starts yt-dlp only when `DECEPTICON_MANAGED_SESSION=1`, which the admitted OpenShell command sets, and refuses `DECEPTICON_OPEN_WEB_SESSION=1` before any subprocess. Public-web yt-dlp is disabled because its internal redirects cannot be checked. The process runner owns fixed arguments, captured stdout and stderr, timeout cancellation and UTF-8 decoding. The crate has no executable entry point yet. We kept the process runner in a private module rather than embedding process details in the Phase 0 router; the router continues to own route decisions, while the pooled adapter owns policy and process admission.

Python can invoke yt-dlp outside an admitted session after its entry checks. Rust deliberately refuses that case because yt-dlp may follow redirects internally, and this adapter cannot inspect each hop. The marker is a routing condition, not proof of kernel admission. The caller must run in a real admitted OpenShell sandbox, whose network policy remains authoritative for the subprocess. Existing Docker packaging installs yt-dlp, but the active `/execute` web command still launches Python.

## Local checks on 2026-12-05

- A temporary fake executable proved the exact argument order and captured JSON stdout. A missing executable and a timed-out executable produced the corresponding Phase 0 error variants. No external media host was contacted.
- `pooled_phase0` integration tests passed **6/6**, including RoE refusal, private-address refusal and unmanaged-session refusal before process creation.
- `cargo +1.100 test --locked --manifest-path runtime/sandbox-web/Cargo.toml --all-targets -q` passed **84/84** tests, including the existing Python-derived Phase 0 route cases.
- `cargo +1.100 clippy --locked --manifest-path runtime/sandbox-web/Cargo.toml --all-targets -- -D warnings`, Cargo format and `git diff --check` passed.

Cargo tests and Clippy ran through `/home/catow/.local/bin/with-build-slot` with the existing shared Cargo target and libclang bundle. Enabling Tokio's process feature added `signal-hook-registry` to `Cargo.lock`. The first compile attempt lacked a valid libclang path and stopped at the dependency build; the corrected environment passed. C: free space was approximately 2.7 GiB after verification, so no fresh build target or Docker image was created.

## Latest public-web restack, 2026-12-06

Rebased the adapter on #1233's public-web boundary and added a refusal before
yt-dlp process creation when `DECEPTICON_OPEN_WEB_SESSION=1`. The focused
integration test now checks that refusal when run under the public-web marker.
Rust format and `git diff --check` passed. The required focused Cargo test was
submitted through the shared build coordinator with a RAM-backed target, but
the coordinator deferred it before compilation: C: had 6.6 GiB free against
its 25 GiB minimum. The prior 84/84 result predates this restack and does not
verify the new guard.

After C: space recovered, the focused test ran with both managed-session and
public-web markers and passed **1/1**. The full Rust all-target suite passed
**85/85**, and Clippy passed with `-D warnings`, all through the shared build
coordinator. The first compile attempt after the pause found that the temporary
libclang bundle had disappeared; restoring it and rerunning the same command
passed. The branch was then rebased onto the squash-merged #1233 commit on
`main`.

## Post-merge base acceptance, 2026-12-06

On the branch rebased to merged `main`, the all-target crate suite passed
**85/85** and Clippy passed with `-D warnings`. The focused yt-dlp test passed
**1/1** again with both `DECEPTICON_MANAGED_SESSION=1` and
`DECEPTICON_OPEN_WEB_SESSION=1`, confirming the public-web refusal on the
current source. Cargo format and `git diff --check` passed. These commands
used the shared build coordinator and existing local target; no new Docker
image or live OpenShell admission was involved.

## Public-web environment review, 2026-12-06

An independent run of the original `pooled_phase0` integration executable with
both session markers exposed two test expectations that assumed the engagement
path: the tests expected RoE and private-address errors after the public-web
guard had already refused yt-dlp. The subprocess was not started. Both tests
now expect the public-web refusal when that marker is set, while retaining the
RoE and SSRF expectations for engagement sessions. With both markers set, the
all-target suite passed **85/85**. The `pooled_phase0` integration suite passed
**6/6** without either session marker. The change affects tests only.

## Limits

This unit verifies process behavior with a local fake executable and the entry refusal paths. The Rust HTTP adapter still uses the legacy managed-session address default; public-web DNS pinning remains a required step before any Rust command cutover. It does not run a live yt-dlp request inside an admitted OpenShell sandbox, the future Rust command envelope, Playwright fallback, or the Docker one-click installation. A user-visible switch from the Python command has not occurred. The PR checks report CI and security results for the final revision.
