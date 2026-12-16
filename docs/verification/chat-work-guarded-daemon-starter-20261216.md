# Guarded daemon starter verification

2026-12-16. Base `5c00819d` in an isolated task worktree.

The retained Python session daemon still starts through one raw authenticated exec and verifies its PID/start identity during health polling. The new explicit-name entry point requires a caller-supplied async guard, which brackets every startup and health exec. The legacy wrapper derives the same policy-bound sandbox name and checks the on-disk RoE hash plus live runtime in that guard.

- `rustfmt --edition 2024 runtime/quantum-agent/src/sandbox/daemon.rs`: exit 0.
- `git diff --check`: exit 0.
- `bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime sandbox::daemon`: exit 75 before compilation. The coordinator measured Windows C: 2.9 GiB free (5 GiB required) and WSL: 749.5 GiB free (20 GiB required).

No native work binding, OpenShell gateway round trip, or desktop Start action was exercised. Do not treat this source change as execution authorization until those checks pass.

Independent read-only review of the two source commits passed for legacy name calculation, command ordering, single-exec behavior and exact daemon readiness identity. No-comments review found and corrected one misleading comment about post-command admission failure. The source remains uncompiled at this head.

Follow-up source review moved health request encoding outside the async exec closure. The raw gRPC client is now acquired before the decisive admission check, immediately before `exec_sandbox`; fake command tests assert acquire → check → exec → check. `rustfmt --edition 2024` and `git diff --check` passed. A focused Cargo retry again exited 75 before compilation with C: 2.8 GiB free and WSL: 749.4 GiB free.
