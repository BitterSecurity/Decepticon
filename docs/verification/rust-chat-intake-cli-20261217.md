# CLI intake conversation verification

This change exposes the Rust Quantum `decepticon_intake` graph as a distinct CLI conversation mode. The client checks graph registration before switching, sending, or restoring an Intake session. It verifies the graph reports the `intake` purpose and omits execution scope, run controls, and model override from Intake requests. An Intake transcript remains a draft; this change does not approve RoE, create a work item, or start execution.

Source: `feat/chat-intake-cli-current`, based on remote `main` at `d74ef5719ff6d1e061a4554bb0af37b0a1ec999b`.

| Local check, 2026-12-17 | Result |
| --- | --- |
| `npm ci --prefer-offline --no-audit --no-fund` | Exit 0; lockfile unchanged. |
| `npm --workspace @decepticon/streaming run build` | Exit 0; supplies the local CLI workspace import. |
| `npm --workspace @decepticon/cli test` | 334 tests passed across 42 files. Intake selection, first send, restore, resume, missing graph, and request metadata are covered. |
| `npm --workspace @decepticon/cli run typecheck` | Exit 0. |
| `git diff --check` | Exit 0. |
| `bash /home/catow/.local/bin/with-build-slot npm --workspace @decepticon/cli run build` | Deferred before compilation, exit 75. Windows C: had 4.8 GiB free against the 5 GiB floor; WSL had 755.8 GiB free against the 20 GiB floor. No production CLI artifact is claimed. |

The first test and typecheck attempt failed because the fresh worktree did not yet contain the shared streaming package's generated `dist` files. Building that workspace package resolved the imports, and the full CLI suite and typecheck then passed. The passing tests use a mock assistant catalog and local HTTP fixtures. A live CLI-to-Rust-server conversation and native desktop flow remain unmeasured; this PR does not claim those integrations.

The Rust graph registration and purpose endpoint were separately verified for the merged core in [the intake core record](rust-chat-intake-graph-20261217.md). An independent source review found no blocking defect in the CLI-to-graph contract. This CLI step keeps its scope to the terminal boundary; WorkStore persistence, server-side thread-purpose pinning, RoE approval, and OpenShell isolation are later units.
