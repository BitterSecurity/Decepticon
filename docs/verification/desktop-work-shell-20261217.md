# Desktop work shell verification, 2026-12-17

Branch base: OSS `main` `a02736e1`. This slice connects a Tauri Rust host to the current private `work_server` for saved work identity and intake turns. It does not run a model, create RoE, or start a sandbox.

## Source and screen mapping

- Manul `src/desktop/main.tsx`, `workspace-surface.tsx`, `chat-workspace.tsx`, `security-chat.tsx`, `desktop.css`, `glass-navigation.css`: compact rail, one rounded workspace, docked composer, narrow right panel, per-work draft, focus return and transcript scroll pin. The native window uses Manul's 1120 × 780 default and 760 × 560 minimum.
- Manul `src/desktop/saas-glass` with its bundled MIT notice: optical underlay and readable fallback. `open-bot-avatar` with bundled MIT notice: glass coordinator avatar. The visible specialist roster waits for actual activity data.
- SaaS `packages/product-ui/src/planning-conversation.tsx`: conversation stays central while intake is pending. No private SaaS source or cloud dependency was copied.
- Old Decepticon desktop branch supplied packaging and avatar definitions; its stdio work transport was rejected because current `main` uses authenticated loopback HTTP.

## Local evidence

- `npm run typecheck -w clients/desktop`: passed.
- `cargo +1.100 fmt --manifest-path clients/desktop/src-tauri/Cargo.toml --all`: passed.
- `git diff --check`: passed.
- Ego Lite Chromium browser preview at 907 × 700: first message created one tab-local preview work; a later message appeared once; switching away and back restored an unsent draft; reload retained the selected work and draft; closing the details panel returned focus to its trigger after animation frame. The preview label stated that it does not use the native service. Screenshot: `C:\Users\catow\Pictures\Screenshots\decepticon-desktop-work-shell-preview-20261217.png`. The TaskSpace and Vite server were closed.

## Remaining native gate

C: had 4.3 GiB available, below the shared build coordinator's 5 GiB floor. The Tauri Rust crate and Windows NSIS resource bundle have not compiled in this branch. Native work create, service restart, home path protection and packaged resource loading remain unverified. The PR must stay draft until those flows run in the packaged Windows app.
