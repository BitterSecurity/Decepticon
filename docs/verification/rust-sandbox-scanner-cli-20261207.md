# Rust sandbox scanner CLI prerequisite

This unit ports `scan_shard` from `packages/decepticon/decepticon/tools/research/scanner_tools.py` into the standalone `runtime/sandbox-scanner` crate. The binary is intended to run inside an admitted OpenShell workload. It is not yet included in the sandbox image or called by the Quantum server, so the active Python scanner and user-facing CLI/TUI flows are unchanged. [Issue #1261](https://github.com/BitterSecurity/Decepticon/issues/1261) remains open.

## Behavior contract

The Rust CLI accepts a root path and the Python tool's shard, extension, and limit options. On valid positive limits, it preserves the Python walk order, noise-directory pruning, cap-before-shard behavior, source and sink pattern order, one candidate per sink kind and line, score formula, stable score ordering, 400-character snippets, and JSON response fields. It also converts CR and CRLF line endings to LF as Python `Path.read_text()` does. The scanner is a prefilter; it does not decide whether a hit is a vulnerability.

The CLI deliberately rejects zero or negative `max_files` and `max_hits` with a JSON error and nonzero exit. Python accepts those values with unintuitive results, including reading one file when `max_files` is zero. Invalid shard and missing-root cases also return JSON errors and nonzero exit. Valid positive-limit results are the parity target. The CLI does not itself restrict a root to an engagement workspace. The later Quantum tool adapter must validate the root against its admitted workspace and execute through `SandboxDaemonClient`, not call this library in the management server.

## Python oracle

Before implementing the Rust tests, the legacy source's heuristic tables and `scan_shard` helper functions were extracted with Python's standard-library `ast` module. A disposable tree contained two route files, a JavaScript source, pruned test/vendor directories, a NUL binary, and a file over 512 KiB. The resulting normalized JSON is committed as `runtime/sandbox-scanner/fixtures/legacy_scan_shard.json`. Its four cases cover an unsharded run, each of two shards, and `max_hits=2`; paths use `$ROOT` so the Rust tests can replay them in a temporary directory. A second source fixture, `runtime/sandbox-scanner/fixtures/legacy_patterns.json`, covers all twelve sink pattern keys. An additional Rust test compares the six source pattern keys and order with the Python oracle. The one-off extraction command and raw terminal log are not committed. The fixtures and Rust corpus construction are the replayable evidence.

The Python source SHA-256 was `2f59d2633900169df39a243614521e3b35822ef83dc6582d37e8c940866965cc`. The normalized fixture hashes were `e1392b2401cdee4082823d007286bb4247599628b394d207526deb642dc51708` and `4247a5d05f525452dc0411ab7d387477f4da3c023007e50a64b76c5953f1856d`, respectively.

## Local verification

- `cargo +1.100 check --manifest-path runtime/sandbox-scanner/Cargo.toml --locked --lib --bin decepticon-sandbox-scanner`: passed.
- `cargo +1.100 test --manifest-path runtime/sandbox-scanner/Cargo.toml --locked --test cli`: eight passed, zero failed after an independent review found and prompted a fix for Python universal-newline normalization. Tests cover the actual binary output, four Python oracle envelopes, all twelve sink keys, six source keys, sharding cap order, symlink handling, invalid UTF-8, CR-only and CRLF files, and zero-limit JSON errors.
- `cargo +1.100 clippy --manifest-path runtime/sandbox-scanner/Cargo.toml --locked --lib --tests -- -D warnings`: passed.
- `cargo +1.100 fmt --manifest-path runtime/sandbox-scanner/Cargo.toml --all -- --check` and `git diff --check`: passed on the final source.

All Cargo checks used `/home/catow/.local/bin/with-build-slot --focused` with `CARGO_TARGET_DIR=/dev/shm/decepticon-sandbox-scanner-target`, no debug info, and incremental compilation disabled. Windows C: had about 14 GiB free during these checks. No full Docker build ran because that was below the local 25 GiB admission.

No production model call, OpenShell execution, sandbox image build, KG write, plugin graph registration, or CLI/TUI parity flow is claimed by this unit.
