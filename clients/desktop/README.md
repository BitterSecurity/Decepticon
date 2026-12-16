# Decepticon Desktop (source preview)

This is the public React desktop interface under development for Decepticon OSS. **Works** is the default screen. A first chat message creates a local work, whose saved first turn and path preparation state can be reopened from the rail. The screen calls typed Tauri `work_*` commands; their native host is a separate integration unit. Later chat turns, RoE approval, runs, findings and evidence are not connected yet.

**Open session preview** keeps the earlier Soundwave planning interface available separately. That preview reads scoped Rust Quantum checkpoints and can run local planning when its owned server is available. Its sessions are not work identities. A local mock model completed a planning run, but a real provider-backed answer and resumed event stream remain unverified.

Run `npm ci` at the repository root, then `npm run dev -w clients/desktop`. The browser shows a clearly labeled demo for the Works screen; its sample data lives only in that tab's session storage. The separate session preview can proxy `/quantum` to a local Rust Quantum API on `127.0.0.1:2025`. `npm run build -w clients/desktop` produces the frontend in `clients/desktop/dist`. This is a browser development build, not an installable native package.

For native Works development, the Tauri host must register the typed `work_create`, `work_list`, `work_get`, `work_first_message` and `work_provision` commands and launch the built `work_server`. The native app never uses demo storage. For the separate planning preview, set `DECEPTICON_DESKTOP_SERVER_BIN` to `desktop_server` from PR #1368 and configure `DECEPTICON_QUANTUM_PLANNING_ROOT`; its process uses an isolated in-memory session store unless a supported persistent store is configured.

The coordinator and all 18 standard specialists use [open-bot-avatar](https://github.com/DominikScholz/open-bot-avatar) 0.5.2 with its glass material. Agent IDs and descriptions come from `runtime/quantum-agent/role_roster.json`; each role maps to a distinct upstream example or gallery shape. The gallery definitions are distributed under the upstream MIT license in `src/assets/avatars/LICENSE.open-bot-avatar`. The repository's existing `assets/logo_banner.png` supplies the wordmark.

[Work screen design](../../docs/design/chat-first-work-screen.md) · [Desktop architecture](../../docs/design/oss-desktop-app.md)
