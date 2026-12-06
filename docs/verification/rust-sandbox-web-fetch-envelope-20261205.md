# Rust sandbox web fetch envelope verification

Proposed PR: [#1235](https://github.com/BitterSecurity/Decepticon/pull/1235), based on `main` after merged [#1234](https://github.com/BitterSecurity/Decepticon/pull/1234). This crate is not the active sandbox command.

## Source contract and design

Python `decepticon_sandbox.web.__main__._cmd_fetch` starts from `FetchResult.to_dict()`, adds `content` and `content_truncated`, and returns exit code 0 or 1 according to `ok`. Above 15,000 Unicode code points it also adds `content_path`, writes the complete body to `<workspace>/.scratch/web_<tag>.html` when a workspace is available, and returns the first 15,000 code points inline even if the write fails.

Two shapes were considered. A single `fetch_envelope` module can own the JSON projection and optional file write. A separate content store and pure envelope module would add a second API for one caller without changing its state ownership. The single module keeps one operation responsible for the output and the optional file. The caller supplies the numeric URL tag because Python's per-process salted `hash(url)` is not a stable cross-language value; deriving a tag belongs with the future Rust command parser. The JSON keys, content, exit code and file behavior are the comparison contract.

## Local checks on 2026-12-05

- Python 3.13 source `test_main.py` passed **8/8**. A direct source probe recorded six boundary cases: short failure, exactly 15,000 Unicode code points, 15,001 code points without a workspace, successful offload, failed-result offload, and a workspace write failure. The source returned the same content lengths, inline lengths, path-key presence and exit codes asserted in Rust.
- Six Rust integration tests cover both exit statuses, the Unicode boundary, absent or empty workspace, complete-body file content, 12-digit decimal tag truncation and an offload write error. `cargo +1.100 test --locked --manifest-path runtime/sandbox-web/Cargo.toml --test fetch_envelope -q` passed **6/6** after the empty-workspace correction.
- The all-target crate suite passed **90/90** after the correction. `cargo +1.100 clippy --locked --manifest-path runtime/sandbox-web/Cargo.toml --all-targets -- -D warnings`, Rust format and `git diff --check` also passed. Cargo tests and Clippy used `/home/catow/.local/bin/with-build-slot` and the existing shared target with the previously extracted libclang bundle; no fresh build target or Docker image was created.

## Public-web restack, 2026-12-06

The fetch envelope was rebased on #1234 after its public-web yt-dlp guard and
#1233's dedicated public-web boundary. The envelope source is unchanged. Rust
format and `git diff --check` passed after rebase. The earlier 90/90 crate
result predates this restack; the shared build coordinator requires 25 GiB of
free C: space and deferred a focused #1234 Cargo gate at 6.6 GiB, so the
restacked crate had not yet passed its required local Cargo gate.

## Post-merge base acceptance, 2026-12-06

Rebased the fetch envelope onto `main` after #1234 merged. The envelope source
did not change. The Rust 1.100 all-target crate suite passed **91/91** through
the shared build coordinator. The current Python `test_main.py` suite passed
**6/6**; its test count differs from the earlier 8/8 source result above.
Direct Python probes covered the 15,000 and 15,001 Unicode code-point cases,
missing workspace, complete-body file write, and failure exit code. Cargo
format and `git diff --check` passed. No live OpenShell request was run.

## Limits

This unit does not add a Rust binary, argument parser, search command, browser fallback or Docker cutover. The active OpenShell `/execute` command remains Python. Python's process-salted `hash(url)` is not reproduced; the future caller must supply a numeric tag, and this module applies Python's first-12-decimal-digits rule. Empty workspace paths are treated as absent, matching the Python CLI. Other file writes follow Python's best-effort behavior, including symlink following and same-tag overwrite; the caller must provide an approved workspace path. No live OpenShell or end-to-end command flow was run. The PR checks report CI and security results for the final revision.
