# Desktop local connections verification — 2026-12-16

Source branch: `feat/desktop-local-settings`, stacked on PR #1430.

| Check | Result |
| --- | --- |
| Desktop TypeScript `npm run typecheck --workspace=@decepticon/desktop` | Passed, exit 0. Reused installed dependencies from `decepticon-chat-work-run-observation-ui-impl` after identical package-lock SHA-256 `28aedc691978aaaf0ae21ee094b0b5506ea734b88756a4a2a8d07be9b3785fd5`. |
| Tauri Cargo check through `with-build-slot` | Exit 75 before compilation. Windows C: 1.1 GiB free, below 5 GiB floor; WSL 747.4 GiB free. |
| Desktop browser preview, 1536 × 706 | Passed: connection fields and preview-only notice rendered as the primary view, no work shell in the DOM, native save button disabled. Screenshot saved at `C:\Users\catow\Pictures\Screenshots\decepticon-local-connections-primary-20261216.png`. This is visual evidence only. |
| Native connection save, Windows key-file ACL, and child spawn | Pending real native verification. |

No live model or OpenShell connection has been measured. This PR must remain draft until focused Rust tests and a native desktop run pass locally.
