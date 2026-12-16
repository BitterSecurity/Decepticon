# Work-owned daemon binding verification

2026-12-16. Base `c7c30ed1` in the guarded daemon task worktree.

`WorkBinding::attach` accepts a protected `ClaimedWorkRun`, rechecks it around work sandbox provisioning, attaches the live work admission source, verifies the approved RoE bytes, starts the daemon using the work-owned sandbox name, and creates a transport from the same source. Each daemon exec checks current admission after the gRPC connection is acquired and again afterward. A setup failure moves only the exact claim generation to `NeedsAttention`; it does not retry an ambiguous command.

Follow-up source review found that the high-level workspace creation helper could retry an Unauthenticated mutation and that the runtime observed during provisioning was not pinned through binding. Workspace creation now uses one raw RPC after fresh authentication and a claim recheck. The binding rejects a runtime identity change before daemon startup.

Follow-up `rustfmt` and `git diff --check` passed. Focused Cargo check again exited 75 before compilation; the coordinator measured C: 2.7 GiB free and WSL: 749.3 GiB free.

- `rustfmt --edition 2024 runtime/quantum-agent/src/sandbox/work.rs runtime/quantum-agent/src/sandbox/work_admission.rs`: exit 0.
- `git diff --check`: exit 0.
- `bash scripts/dev-rust.sh --focused check -p decepticon-quantum-runtime`: exit 75 before compilation. Shared coordinator reported C: 2.8 GiB free (5 GiB required) and WSL: 749.3 GiB free (20 GiB required).

The fake receipt unit test is source only; Cargo could not run. The binding has no desktop Start, graph, or native OpenShell caller. A real gateway round trip and native package verification remain required before execution is exposed.

Independent final source review passed after the raw workspace-create and runtime-pinning fixes. It found no additional source-level defect in claim, approval, time-window, digest, receipt-renewal or generation-scoped failure handling. No-comments review found no suppressions or misleading comments. The receipt test checks only its local predicate; it does not establish the live gateway boundary.
