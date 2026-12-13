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
creating it. The default lives inside the Git common directory. The main
worktree uses `decepticon-cargo-target`; each linked worktree uses
`decepticon-cargo-target-<worktree-name>-<hash>`, where the hash is derived
from the worktree's canonical path, so the same worktree always resolves to
the same directory. Worktrees must not share one target directory: with a
shared target, Cargo can execute a stale test binary built from another
worktree's divergent sources without recompiling (#1327). Downloaded crates
stay shared in `CARGO_HOME`, outside the target directory, so this does not
duplicate the registry cache. A separate clone has its own cache. Removing a
worktree leaves its target directory behind; prune it manually once no task
needs it. The wrapper never deletes caches itself. Existing per-worktree
`target` directories are left alone. Set `CARGO_TARGET_DIR` to keep an
intentional task-specific or RAM-backed target; Cargo treats a relative
override relative to `runtime/quantum-agent`. An explicit override shared
across divergent worktrees reintroduces the #1327 staleness risk.

The wrapper defaults to `CARGO_INCREMENTAL=0`, `CARGO_BUILD_JOBS=2`, and
`CARGO_PROFILE_DEV_DEBUG=CARGO_PROFILE_TEST_DEBUG=line-tables-only`, but respects
explicit environment values. Line tables retain file and line information in
backtraces with less debug data; variable inspection in a debugger may be
limited. Disabling incremental compilation saves disk space and may increase
rebuild time. Two jobs reduce peak memory and pagefile growth but may make a
cold build slower. Shared target locks can also make concurrent builds wait.
The cache itself still grows with dependencies, features, profiles and compiler
versions; monitor free space before full builds. The release profile is not
changed by these defaults.

On WSL 2, check the host drive with `df -h /mnt/c` before a build. `df -h /`
shows the Linux virtual disk's maximum capacity and can report ample free
space while Windows C: is nearly full. The build-slot coordinator checks both
when installed. WSL's virtual disk grows as Linux writes data; shrinking or
reconfiguring that disk requires separate machine-level coordination and is
outside this wrapper.

When `$HOME/.local/bin/with-build-slot` exists, the wrapper uses it for the
machine's disk admission and build serialization. `DECEPTICON_BUILD_SLOT` can
point to another local coordinator. Without either, Cargo runs directly and
its target lock protects the shared cache. `--focused` is for the coordinator's
limited `check`, `test`, or `clippy` commands; full suites use normal mode.

The wrapper only changes local development compilation. Keep the required
full Cargo, Docker, provider, OpenShell and CLI/TUI checks for the v3 release,
using the release instructions and recording actual results. Do not delete
shared caches, worktrees or verified artifacts while another task uses them.

References: [Cargo build cache](https://doc.rust-lang.org/cargo/reference/build-cache.html),
[Cargo profiles](https://doc.rust-lang.org/cargo/reference/profiles.html), and
[Microsoft WSL disk space](https://learn.microsoft.com/en-us/windows/wsl/disk-space).
