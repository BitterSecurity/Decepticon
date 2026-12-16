# Work-owned intake timeline verification — 2026-12-16

Head: `feat/chat-work-intake-turn` (commit recorded after source review).

- `git diff --check`: pass.
- `cargo fmt --manifest-path runtime/quantum-agent/Cargo.toml -- --check`: pass.
- `cargo fmt --manifest-path clients/desktop/src-tauri/Cargo.toml -- --check`: pass.
- `npm run typecheck -w clients/desktop`: pass using the existing dependency installation from the sibling UI worktree, linked temporarily and then removed.
- Follow-up source check: the renderer fetches the cursor one turn at a time until the timeline ends and discards stale work-selection responses. A server test now covers two 1 MiB JSON-escaped turns and rejects a two-turn page request; the Rust test has not run under the current C: constraint.
- Focused Rust test and native Tauri compile: not run. The shared build coordinator requires at least 5 GiB on Windows C:, which had about 3.85 GiB free. The source-only result does not prove schema migration or native command execution.

The v2 migration backfills one pending intake turn from each v0/v1 work's first message. New work creation commits the first turn in the same transaction. Later turns use a per-work request ID and reject a changed message on retry. Timeline pages are capped at one turn because each allowed message may expand to nearly 6 MiB in JSON, while the pipe frame is capped at 8 MiB. The interface stores only pending user turns; model invocation, assistant projection, Quantum thread ownership, approval, and sandbox admission remain unconnected.
