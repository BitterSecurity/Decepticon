# Rust development builds

Run these commands from the Decepticon task worktree. The wrapper runs Cargo in
`runtime/quantum-agent`; specify the required toolchain and lockfile as usual:

```bash
scripts/dev-rust.sh --print-target-dir
scripts/dev-rust.sh --focused +1.100 test --locked --lib
scripts/dev-rust.sh +1.100 test --locked --all-targets
scripts/dev-rust.sh +1.100 clippy --locked --all-targets -- -D warnings
```

`--print-target-dir` prints the effective cache path without building or
creating it. The default is `decepticon-cargo-target` inside the Git common
directory, so task worktrees of one clone share dependency and local-crate
artifacts. Cargo can mistake another worktree's local crate for a fresh build
when this worktree's source timestamps are older. For compilation commands,
the wrapper refreshes the current worktree's Rust source timestamps **after**
acquiring the shared build slot and before starting Cargo. This makes Cargo
rebuild the local crate while preserving shared dependencies and the single
target. Noncompiling commands such as `fmt`, `metadata`, `fetch`, and `tree`, and
`--print-target-dir`, do not refresh sources. Other subcommands are treated as
compiling unless listed as read-only in `scripts/dev-rust.sh`.

An existing `RUSTC_WRAPPER` or `RUSTC_WORKSPACE_WRAPPER` is left unchanged.
Without the installed coordinator, `flock` (Linux) or `lockf` (macOS/BSD)
holds a Git-common lock for refresh and compilation. The script exits if
neither lock utility is available. Run Cargo through `scripts/dev-rust.sh` when
sharing the target. Direct Cargo calls with the shared target can still reuse
stale artifacts from another worktree. A separate clone has its own cache.
Existing per-worktree `target` directories are left alone. Set
`CARGO_TARGET_DIR` to keep an intentional task-specific or RAM-backed target;
Cargo treats a relative override relative to `runtime/quantum-agent`.

The wrapper defaults to `CARGO_INCREMENTAL=0`, `CARGO_BUILD_JOBS=2`, and
`CARGO_PROFILE_DEV_DEBUG=CARGO_PROFILE_TEST_DEBUG=line-tables-only`, but respects
explicit environment values. Line tables retain file and line information in
backtraces with less debug data; variable inspection in a debugger may be
limited. Disabling incremental compilation saves disk space and may increase
rebuild time. Two jobs reduce peak memory and pagefile growth but may make a
cold build slower. Shared target locks can also make concurrent builds wait.
The cache itself still grows with dependencies, features, profiles and compiler
versions; monitor free space before full builds. Every compilation command
rebuilds the local crate, including repeat checks in the same worktree. In a
current Decepticon measurement this cost 26–72 seconds for focused check,
test, and Clippy runs. The release profile is not changed by these defaults.

On WSL 2, check the host drive with `df -h /mnt/c` before a build. `df -h /`
shows the Linux virtual disk's maximum capacity and can report ample free
space while Windows C: is nearly full. The build-slot coordinator checks both
when installed. WSL's virtual disk grows as Linux writes data; shrinking or
reconfiguring that disk requires separate machine-level coordination and is
outside this wrapper.

When `$HOME/.local/bin/with-build-slot` exists, the wrapper uses it for the
machine's disk admission and build serialization. `DECEPTICON_BUILD_SLOT` can
point to another local coordinator. Without either, a Git-common file lock
keeps source refresh and compilation together. `--focused` is for the
coordinator's limited `check`, `test`, or `clippy` commands; full suites use
normal mode.

The wrapper only changes local development compilation. Keep the required
full Cargo, Docker, provider, OpenShell and CLI/TUI checks for the v3 release,
using the release instructions and recording actual results. Do not delete
shared caches, worktrees or verified artifacts while another task uses them.

References: [Cargo build cache](https://doc.rust-lang.org/cargo/reference/build-cache.html),
[shared build-dir caveat](https://github.com/rust-lang/cargo/issues/17312),
[Cargo profiles](https://doc.rust-lang.org/cargo/reference/profiles.html), and
[Microsoft WSL disk space](https://learn.microsoft.com/en-us/windows/wsl/disk-space).
