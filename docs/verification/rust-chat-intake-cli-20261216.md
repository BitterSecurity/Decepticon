# CLI intake conversation local verification

This stacked CLI unit adds the `intake` purpose to the current terminal client. Intake uses a separate thread from Soundwave and Red, omits execution scope and model-control settings, displays INTAKE, resumes only current-format intake records, and refuses to switch or restore when `/assistants/search` does not register `decepticon_intake`. A draft conversation is not an approved RoE or a persisted scope proposal.

On 2026-12-16, the source candidate at `bb6bcc7e` ran these checks in `/home/catow/GIT/decepticon-chat-intake-graph` before the split:

| Check | Observed result |
| --- | --- |
| `npm --workspace @decepticon/cli test -- src/hooks/useAgent.test.tsx` | 86/86 passed after three missing-graph regressions failed on the prior head. Selection, environment-selected first send, and saved restoration refused an absent graph without changing the current thread or sending a model request. |
| `npm --workspace @decepticon/cli test` | 334/334 passed across 42 files. Earlier review regressions for intake resume and INTAKE labels had failed 3/97 before correction, then passed. |
| `npm --workspace @decepticon/cli run typecheck` | Exit 0, after the local `@decepticon/streaming` workspace build. |
| `git diff --check` | Exit 0. |

An optional CLI production build through the shared build coordinator returned 75 before starting: Windows C: had 4.7 GiB free against the coordinator's 5 GiB minimum; WSL had 755.0 GiB free. No new production CLI artifact was claimed. Exact-head checks on this split branch are recorded below when available.

In the split CLI worktree, the ten affected CLI source and test files were byte-identical to `bb6bcc7e`. To avoid duplicating 222 MiB of installed packages during C: pressure, the test run temporarily linked the existing `node_modules` directories from the inactive source worktree; the links were removed afterward. Vitest reported its root as `/home/catow/GIT/decepticon-chat-intake-cli/clients/cli`, so it executed this branch's files. `npm --workspace @decepticon/cli test -- src/hooks/useAgent.test.tsx` passed 86/86, the full `npm --workspace @decepticon/cli test` passed 334/334 across 42 files, `npm --workspace @decepticon/cli run typecheck` exited 0, and `git diff --check` exited 0 at this split source head.

The tests use a mock graph catalog and a real local HTTP thread-store fixture. They do not prove a real Rust or Python server compatibility run, WorkStore persistence, server-side thread-purpose pinning, RoE approval, OpenShell isolation or desktop behavior. The core graph's separate verification is [here](rust-chat-intake-graph-20261216.md).
