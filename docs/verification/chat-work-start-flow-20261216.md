# Chat work Start verification — 2026-12-16

Source branch: `feat/chat-work-start-flow`, stacked on PR #1429.

| Check | Result |
| --- | --- |
| Focused Rust check `bash scripts/dev-rust.sh --focused check -p decepticon-quantum-runtime` | Deferred, exit 75 before compile: Windows C: 1.2 GiB free, 5 GiB required; WSL 747.5 GiB free, 20 GiB required. |
| Rust formatter and `git diff --check` | Passed. |
| Cargo metadata `--no-deps` | Passed. |
| Desktop TypeScript `npm run typecheck --workspace=@decepticon/desktop` | Passed (`tsc --noEmit`, exit 0), using a symlink to the existing node_modules in `decepticon-chat-work-run-observation-ui-impl`; both worktrees have package-lock SHA-256 `28aedc691978aaaf0ae21ee094b0b5506ea734b88756a4a2a8d07be9b3785fd5`. |
| Desktop browser preview, 1536 × 706 | Passed the affected preview flow: created a synthetic work, opened scope review, confirmed the preview banner and zero Start buttons. Screenshot saved at `C:\Users\catow\Pictures\Screenshots\decepticon-start-flow-demo-scope-review-20261216.png`. This does not exercise native Start. |
| Native run | Pending. Browser preview cannot validate native execution. |

No live model, OpenShell, Tauri installer, or real sandbox measurement is claimed. The Start command and UI require local compile, behavioral tests, and desktop flow verification before this PR can be ready to merge.

Source review found and corrected a reconciliation gap: a durable `pending` intent is still polled until `claimed` or terminal, while claimed runs use the sequence cursor so later findings are retained. Rust behavior remains unverified until the shared build slot admits a check.
