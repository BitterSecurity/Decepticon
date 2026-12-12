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
directory, so task worktrees of one clone use the same Cargo target. A separate
clone has its own cache. Existing per-worktree `target` directories are left
alone. Set `CARGO_TARGET_DIR` to keep an intentional task-specific or RAM-backed
target; Cargo treats a relative override relative to `runtime/quantum-agent`.

The wrapper defaults to `CARGO_INCREMENTAL=0` and `CARGO_BUILD_JOBS=2`, but
respects explicit environment values. Disabling incremental compilation saves
disk space and may increase rebuild time. Two jobs reduce peak memory and
pagefile growth but may make a cold build slower. Shared target locks can also
make concurrent builds wait. The cache itself still grows with dependencies,
features, profiles and compiler versions; monitor free space before full builds.

When `$HOME/.local/bin/with-build-slot` exists, the wrapper uses it for the
machine's disk admission and build serialization. `DECEPTICON_BUILD_SLOT` can
point to another local coordinator. Without either, Cargo runs directly and
its target lock protects the shared cache. `--focused` is for the coordinator's
limited `check`, `test`, or `clippy` commands; full suites use normal mode.

The wrapper only changes local development compilation. Keep the required
full Cargo, Docker, provider, OpenShell and CLI/TUI checks for the v3 release,
using the release instructions and recording actual results. Do not delete
shared caches, worktrees or verified artifacts while another task uses them.
