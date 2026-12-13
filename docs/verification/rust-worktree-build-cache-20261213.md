# Rust worktree build cache, 2026-12-13

## Cause and choice

The original `scripts/dev-rust.sh` pointed every worktree at the same Git-common `CARGO_TARGET_DIR`. In a disposable real Cargo 1.100 two-worktree fixture, B's test executable contained `b_marker`, then A's older source ran that same executable instead of its own `a_marker`. The second Cargo command said it finished in 0.01 seconds without compiling A. The identical failure class occurred during the live #1328 operator API verification; that initial result was discarded and tracked as [#1327](https://github.com/BitterSecurity/Decepticon/issues/1327). [Cargo's upstream report](https://github.com/rust-lang/cargo/issues/17312) records the same cross-worktree cache behavior.

Three designs were compared with an A→B→A→A real Cargo sequence on disposable temporary storage:

| Design | A→B→A→A correctness | Fourth call | Tiny target bytes | Constraint |
| --- | --- | --- | ---: | --- |
| Refresh every call inside the build lock | Correct each time | 0.288 s, rebuilt local crate | 7,238,235 | Repeated local compilation |
| Refresh only when a `last_worktree` marker changes | Correct for script-only calls | 0.032 s, reused local crate | 7,238,235 | A raw B Cargo call bypassed the marker; the next A call ran B's test |
| Absolute per-worktree `RUSTC_WORKSPACE_WRAPPER` path | Correct for test calls | 0.037 s, reused local crate | 14,475,028 | Local artifacts accumulate after a worktree is removed; Clippy overrides the wrapper |

The existing Git-common target was about 12 GiB, so full per-worktree targets would duplicate dependencies. A distinct workspace wrapper did preserve shared dependencies, but its extra local outputs grew the tiny target roughly twofold; a Decepticon check/test/Clippy sequence grew the rounded Git-common target size from 12 to 13 GiB amid other active jobs. [`cargo clippy` substitutes its own workspace wrapper](https://github.com/rust-lang/rust-clippy/blob/main/src/main.rs), so that design also needed a separate fix. The marker saved a repeat compilation but could not detect a raw Cargo invocation that bypassed the script. The chosen design refreshes the current worktree's Rust source timestamps on every compilation command **after** the shared build slot is acquired. This keeps one artifact namespace and recompiles only the local crate; the fixture reused its external dependency. Without the coordinator, `flock` or `lockf` holds a Git-common lock around refresh and Cargo. Noncompiling commands do not refresh source timestamps. [Cargo's build cache reference](https://doc.rust-lang.org/cargo/reference/build-cache.html) explains the shared target and dep-info model.

## Reproducible checks

`bash scripts/tests/test-dev-rust-cache.sh` creates two tiny Git worktrees and one shared target under temporary storage, then removes the fixture. It uses a shared external path dependency to test reuse. The final script passed with Cargo 1.100:

```text
Direct shared-target test: stale B executable reproduced in A.
Every-call refresh: A executable correct after B and on repeat; external dependency reused.
Wrapped build: local crate compiled while external dependency was reused.
Raw Cargo bypass: next wrapped A call still rebuilt A.
Direct shared-target Clippy: stale A check reproduced.
Wrapped Clippy: A checked after B; external dependency reused.
Noncompiling queries: metadata and target-dir query left source timestamps unchanged.
```

The current Decepticon worktree then passed these shared-slot gates with Cargo 1.100 and the existing lockfile:

- Final-design focused `check --locked -p decepticon-quantum-runtime` passed in 26.05 s and logged `Checking decepticon-quantum-runtime`.
- Final-design focused `test --locked --test operator_api` compiled the local crate in 1 min 12 s: four tests passed, two Node.js 24 CLI integration tests were ignored by their test conditions.
- Final-design focused `clippy --locked --lib -- -D warnings` passed in 33.27 s and logged `Checking decepticon-quantum-runtime`.
- `bash -n` passed for all changed shell scripts. `shellcheck` was not installed. `bash scripts/dev-rust.sh --print-target-dir` still reported the existing Git-common target.

The C: free-space samples before and after these gates remained above the user-set 5 GiB admission threshold. Other sessions were active, so changes in free-space totals cannot be attributed to this task. The fixture used disposable temporary storage and did not remove the shared target or other worktrees.

## Limits

This protects compilation commands run through `scripts/dev-rust.sh` under the shared slot or its no-coordinator file lock. A direct Cargo command with the shared `CARGO_TARGET_DIR` can still reuse stale local outputs, but the next scripted compilation refreshes and rebuilds the caller's local crate. Repeated scripted commands also rebuild the local crate; that time cost is the deliberate disk and correctness tradeoff. An unrecognized Cargo subcommand is treated as compiling and refreshed. The existing Rust target is retained; inactive generated outputs still need the normal verified cleanup lifecycle. This change does not validate the v3 release or change production runtime behavior.
