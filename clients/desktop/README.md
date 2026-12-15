# Decepticon Desktop (source preview)

This is the public React desktop interface under development for Decepticon OSS. Chat is the entry point; sessions, progress and evidence will remain visible in the adjacent workbench. The current source preview reads existing Rust Quantum session metadata and scoped checkpoint conversation text. The Rust host now has a tested verifier for the signed session-page contract proposed in [PR #1368](https://github.com/BitterSecurity/Decepticon/pull/1368), but it is not yet connected to a desktop-owned child process. It does not start or resume a run, load findings, or authenticate the service process. The disabled composer is a draft input, not a working agent chat.

Run `npm ci` at the repository root, then `npm run dev -w clients/desktop`. The development server proxies `/quantum` to a Rust Quantum API on `127.0.0.1:2025`; no cloud service is used. `npm run build -w clients/desktop` produces the frontend in `clients/desktop/dist`. This is a browser development build, not an installable native package.

The coordinator and all 18 standard specialists use [open-bot-avatar](https://github.com/DominikScholz/open-bot-avatar) 0.5.2 with its glass material. Agent IDs and descriptions come from `runtime/quantum-agent/role_roster.json`; each role maps to a distinct upstream example or gallery shape. The gallery definitions are distributed under the upstream MIT license in `src/assets/avatars/LICENSE.open-bot-avatar`. The repository's existing `assets/logo_banner.png` supplies the wordmark.

[Architecture and acceptance](../../docs/design/oss-desktop-app.md)
