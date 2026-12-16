# Work-owned daemon binding verification

2026-12-16. Base `c7c30ed1` in the guarded daemon task worktree.

`WorkBinding::attach` accepts a protected `ClaimedWorkRun`, rechecks it around work sandbox provisioning, attaches the live work admission source, verifies the approved RoE bytes, starts the daemon using the work-owned sandbox name, and creates a transport from the same source. Each daemon exec checks current admission after the gRPC connection is acquired and again afterward. A setup failure moves only the exact claim generation to `NeedsAttention`; it does not retry an ambiguous command.

- `rustfmt --edition 2024 runtime/quantum-agent/src/sandbox/work.rs runtime/quantum-agent/src/sandbox/work_admission.rs`: exit 0.
- `git diff --check`: exit 0.
- `bash scripts/dev-rust.sh --focused check -p decepticon-quantum-runtime`: exit 75 before compilation. Shared coordinator reported C: 2.8 GiB free (5 GiB required) and WSL: 749.3 GiB free (20 GiB required).

The fake receipt unit test is source only; Cargo could not run. The binding has no desktop Start, graph, or native OpenShell caller. A real gateway round trip and native package verification remain required before execution is exposed.
