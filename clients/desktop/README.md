# Decepticon Desktop (source preview)

This is the public React desktop interface under development for Decepticon OSS. Chat is the entry point; sessions, progress and evidence will remain visible in the adjacent workbench. The browser preview reads an existing Rust Quantum API. In the native app, the host can start a scoped child process from the separately proposed [owned server in PR #1368](https://github.com/BitterSecurity/Decepticon/pull/1368), authenticate its API, verify signed session pages and read scoped checkpoint conversations. The installed app still needs a bundled server binary, local model settings, persistent storage and native file and port ownership checks. It does not start or resume a run or load findings. The disabled composer is a draft input, not a working agent chat.

Run `npm ci` at the repository root, then `npm run dev -w clients/desktop`. The development server proxies `/quantum` to a Rust Quantum API on `127.0.0.1:2025`; no cloud service is used. `npm run build -w clients/desktop` produces the frontend in `clients/desktop/dist`. This is a browser development build, not an installable native package.

During native development, set `DECEPTICON_DESKTOP_SERVER_BIN` to the built `desktop_server` from PR #1368. The child inherits the Rust Quantum model configuration variables and needs an existing `DECEPTICON_QUANTUM_PLANNING_ROOT`. Enter an engagement and select **Start local process** in the workbench. The process uses an isolated in-memory session store unless a supported persistent store is configured. Closing the app or changing scope stops its child.

The coordinator and all 18 standard specialists use [open-bot-avatar](https://github.com/DominikScholz/open-bot-avatar) 0.5.2 with its glass material. Agent IDs and descriptions come from `runtime/quantum-agent/role_roster.json`; each role maps to a distinct upstream example or gallery shape. The gallery definitions are distributed under the upstream MIT license in `src/assets/avatars/LICENSE.open-bot-avatar`. The repository's existing `assets/logo_banner.png` supplies the wordmark.

[Architecture and acceptance](../../docs/design/oss-desktop-app.md)
