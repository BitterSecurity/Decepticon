# Rust scanner candidate ranking prerequisite

The Rust `rank_candidates` tool merges scanner shards for the future Quantum plugin graph. It does not read the target repository. The default Python Compose service still owns the active scanner. This change does not close [issue #1261](https://github.com/BitterSecurity/Decepticon/issues/1261).

## Source contract

The Python source is `packages/decepticon/decepticon/tools/research/scanner_tools.py::rank_candidates`. Both implementations accept one shard object, an array of shard objects, and adjacent or newline-separated objects. They count raw hits, deduplicate by `(path, int(line), sink_kind)`, keep the highest-scored original object, sort by descending score with stable ties, and return at most `max(0, top_k)` candidates. The Rust parser also handles braces inside JSON strings when objects are concatenated. The tool leaves every extra hit field intact.

## Local verification

On the task branch based on `8c374dc0cd8c90970288a5f3d25d8fa004d2fb80`:

- The Python source functions were extracted with `ast` and run as a read-only migration oracle. Array, newline-separated, and adjacent shard objects all returned four raw hits, three unique hits, and the same descending candidate order. A negative `top_k` returned no candidates.
- The one-off Python oracle command and raw output were not retained. The equivalent inputs and expected values are committed in the Rust tests, so this comparison is recorded evidence rather than an independently replayable oracle script.
- `cargo +1.100 test --manifest-path runtime/quantum-agent/Cargo.toml --locked --lib research::scanner::tests`: 2 passed, 0 failed, 293 filtered. The tests cover those input shapes, numeric-string and invalid line deduplication, preserved extra fields, stable ties, and a `rank_candidates` call through a public Quantum Agent/Harness graph. The graph uses `GenericFakeChatModel` inside `#[cfg(test)]` only. Its tool result had the configured `UNTRUSTED_TOOL_OUTPUT` wrapper.
- `cargo +1.100 clippy --manifest-path runtime/quantum-agent/Cargo.toml --locked --lib --tests -- -D warnings`: passed on the final source.
- `cargo +1.100 fmt --manifest-path runtime/quantum-agent/Cargo.toml --all -- --check` and `git diff --check`: passed on the final source.

The Cargo test and Clippy commands ran through `/home/catow/.local/bin/with-build-slot --focused` with a disposable `/dev/shm/decepticon-scanner-ranker-target` build directory, no debug info, and incremental compilation disabled. The shared Windows C: drive had about 15 GiB free during these checks. This is below the local 25 GiB admission for a full Docker image build.

No Docker image, real model call, scanner file walk, knowledge-graph write, or CLI/TUI flow is included in this isolated unit. The plugin graph cannot be registered until `scan_shard`, `kg_add_candidate`, plugin role wiring, and OpenShell execution are verified together.
