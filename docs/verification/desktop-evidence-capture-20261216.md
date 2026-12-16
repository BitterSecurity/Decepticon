# Desktop evidence capture verification — 2026-12-16

Base: `origin/main` `2436796bfdc0ad88ceed9f416881605f9c58c4a5`. Task branch: `feat/desktop-evidence-capture`, stacked on Finding detail PR #1440. The design is [documented separately](../design/desktop-evidence-capture.md).

## Local checks

- `npm run typecheck` in `clients/desktop`: passed after the final UI correction.
- `cargo fmt --manifest-path runtime/quantum-agent/Cargo.toml -- --check`: passed.
- `python3 -m compileall -q` on the daemon app and new test: passed.
- Isolated execution of the daemon's `_read_bounded_evidence` function from its AST: passed regular file, symlink refusal, traversal refusal, and size refusal using a temporary workspace. This does not exercise the FastAPI route or managed OpenShell transport.
- New focused Rust test covers invalid capture rollback, successful atomic projection, cross-work denial, and saved-byte tampering. It could not run locally because the shared Cargo build slot returned 75.
- Ego Lite desktop browser preview at `http://127.0.0.1:1423/?findings-preview`: created a synthetic work, opened Findings and its PNG Evidence record, confirmed the PNG decoded at 160 × 72 pixels and `Save evidence file` uses `preview.png`. Screenshot: `C:\Users\catow\Pictures\Screenshots\decepticon-evidence-detail-preview-20261216.png`. The TaskSpace was finished and Vite stopped. This preview does not call native IPC, a model, or a sandbox.

## Limits before merge readiness

- `bash /home/catow/.local/bin/with-build-slot npm run build` in `clients/desktop` returned **75** before building: Windows C: 0.6 GiB free, 5 GiB required; WSL 747.3 GiB free. The same shared-slot headroom prevents the affected Rust Cargo check. No build result is claimed.
- The added Python pytest cannot be collected in this worktree's current `.venv` because `fastapi` and `pytest` are absent. Dependencies were not installed while C: is under the build floor. The AST check above qualifies only the low-level reader.
- Native Tauri IPC and an actual admitted OpenShell run remain unverified. Keep this PR draft until applicable local Rust, Python, production build, and native functional verification run.
