# Desktop RoE card verification · 2026-12-17

Base: #1525 `a5560b3d`. This branch adds the native RoE review card and host commands against the authenticated API in draft #1528. The backend and native package have not been integrated into one verified installer.

- `npm ci --ignore-scripts --prefer-offline`: passed in this worktree.
- `npm run typecheck -w clients/desktop`: passed at `93fffd43`.
- `cargo fmt --manifest-path clients/desktop/src-tauri/Cargo.toml -- --check`: passed at `93fffd43`.
- `git diff --check a5560b3d...HEAD`: passed at `93fffd43`.
- `bash ~/.local/bin/with-build-slot cargo check --locked --manifest-path clients/desktop/src-tauri/Cargo.toml`: exit 75 before compilation. Windows C: had 3.3 GiB free against the coordinator's 5 GiB floor; WSL had 751.8 GiB free.
- Ego Lite browser preview at 907×700: created a tab-local work, opened the chat RoE card, confirmed the compact card keeps avatar, conversation and composer visible, and confirmed Save is disabled and Approve absent in preview. Screenshot: `C:\Users\catow\Pictures\Screenshots\decepticon-roe-card-preview-compact-20261217.png`. Preview data never reaches the native service.
- Independent current-head review: PASS with limitations. The original stale candidate race, approved receipt unmount and oversized dark form were fixed before re-review.

Native Tauri compilation, OS confirmation/cancel behavior, exact #1528 service integration, and an installer launch remain unverified. Keep the PR draft until those flows pass on the current head.
