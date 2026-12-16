# Desktop RoE card verification · 2026-12-17

Base: #1525 `a5560b3d`. This branch adds the native RoE review card and host commands against the authenticated API in draft #1528. The backend and native package have not been integrated into one verified installer.

- `npm ci --ignore-scripts --prefer-offline`: passed in this worktree.
- `npm run typecheck -w clients/desktop`: passed at `93fffd43`; repeated after the expanded-card scroll fix.
- `cargo fmt --manifest-path clients/desktop/src-tauri/Cargo.toml -- --check`: passed at `93fffd43`; the follow-up changes only React and CSS.
- `git diff --check a5560b3d...HEAD`: passed at `93fffd43`; repeat for the final head below.
- `bash ~/.local/bin/with-build-slot cargo check --locked --manifest-path clients/desktop/src-tauri/Cargo.toml`: exit 75 before compilation. Windows C: had 3.3 GiB free against the coordinator's 5 GiB floor; WSL had 751.8 GiB free.
- Ego Lite browser preview at 907×700: created a tab-local work, opened the chat RoE card, confirmed the compact card keeps avatar, conversation and composer visible, and confirmed Save is disabled and Approve absent in preview. Screenshot: `C:\Users\catow\Pictures\Screenshots\decepticon-roe-card-preview-compact-20261217.png`. Preview data never reaches the native service.
- Expanded-card follow-up at `70193791`: the first capture exposed a scroll jump to the bottom and an overlapping preview notice. After the fix, clicking Review scope leaves the card heading and first required fields in view (`cardTop=272`, `clientTop=428` at 907×700); the composer stays visible (`composerTop=550`). The preview notice is in normal flow, and both the client input and composer accepted text. Scrolling to the bottom shows Save at `top=453`, above the composer. Screenshots: `C:\Users\catow\Pictures\Screenshots\decepticon-roe-card-expanded-fixed-20261217.png` and `decepticon-roe-card-expanded-bottom-20261217.png` in the same directory. Save remains disabled in browser preview.
- Independent current-head review: PASS with limitations. The original stale candidate race, approved receipt unmount and oversized dark form were fixed before re-review.

Native Tauri compilation, OS confirmation/cancel behavior, exact #1528 service integration, and an installer launch remain unverified. Keep the PR draft until those flows pass on the current head.
