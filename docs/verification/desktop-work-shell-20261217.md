# Desktop work shell verification, 2026-12-17

Branch base: OSS `main` `a02736e1`. This slice connects a Tauri Rust host to the current private `work_server` for saved work identity and intake turns. It does not run a model, create RoE, or start a sandbox.

## Source and screen mapping

- Manul `src/desktop/main.tsx`, `workspace-surface.tsx`, `chat-workspace.tsx`, `security-chat.tsx`, `desktop.css`, `glass-navigation.css`: compact rail, one rounded workspace, docked composer, narrow right panel, per-work draft, focus return and transcript scroll pin. The native window uses Manul's 1120 × 780 default and 760 × 560 minimum.
- Manul `src/desktop/saas-glass` with its bundled MIT notice: optical underlay and readable fallback. `open-bot-avatar` with bundled MIT notice: glass coordinator avatar. The visible specialist roster waits for actual activity data.
- SaaS `packages/product-ui/src/planning-conversation.tsx`: conversation stays central while intake is pending. No private SaaS source or cloud dependency was copied.
- Old Decepticon desktop branch supplied packaging and avatar definitions; its stdio work transport was rejected because current `main` uses authenticated loopback HTTP.
- Manul `src-tauri/src/lib.rs:43-48` and `src-tauri/src/background.rs:91-97`: Windows-only Tauri single-instance plugin shows, unminimizes, and focuses the `main` window when a second launch arrives. Decepticon uses the same three window actions on its explicit `main` window label; it does not adopt Manul's background/tray mode.

## Local evidence

- `npm run typecheck -w clients/desktop`: passed.
- `cargo +1.100 fmt --manifest-path clients/desktop/src-tauri/Cargo.toml --all`: passed.
- After adding Windows-only single-instance handling, `cargo +1.100 fmt --manifest-path clients/desktop/src-tauri/Cargo.toml --all -- --check` and `cargo +1.100 metadata --manifest-path clients/desktop/src-tauri/Cargo.toml --locked --offline --format-version 1 --no-deps --filter-platform x86_64-pc-windows-msvc` passed. These resolve the manifest and lockfile but do not compile the callback.
- After removing five unused desktop host dependencies, `cargo +1.100 metadata --manifest-path clients/desktop/src-tauri/Cargo.toml --locked --offline --format-version 1 --no-deps` passed on `d55b818c`. Full offline dependency metadata could not complete because an Android transitive crate is not cached locally; this does not verify compilation.
- `git diff --check`: passed.
- Ego Lite Chromium browser preview at 907 × 700: first message created one tab-local preview work; a later message appeared once; switching away and back restored an unsent draft; reload retained the selected work and draft; closing the details panel returned focus to its trigger after animation frame. At Manul's 1120 × 780 native baseline, the central conversation, 64 px rail, 282 px details panel and docked composer were visible. The preview label stated that it does not use the native service. Screenshots: `C:\Users\catow\Pictures\Screenshots\decepticon-desktop-work-shell-preview-20261217.png` and `C:\Users\catow\Pictures\Screenshots\decepticon-desktop-work-shell-1120-20261217.png`. Both TaskSpaces and Vite servers were closed.
- Ego Lite delayed preview requests (`?previewDelayMs=900`): started a saved turn in work Alpha, selected Beta before completion, and confirmed Beta's heading and transcript stayed visible while Alpha gained exactly one saved turn. Repeated with delayed new-work creation: Gamma was saved but selection remained Beta. Simulated a preview storage failure during an Alpha send, switched to Beta, and confirmed the error did not appear in Beta while Alpha's text and request ID remained in local storage for retry. This is renderer race evidence only; the preview adapter does not test the Rust service.
- The native host maps known WorkService error codes to user-facing recovery text. This mapping is source-reviewed but awaits native execution under the package gate.
- Final 1120 × 780 screenshot was captured from UI code head `546e3271` at 2026-12-17 05:49:17 KST. It shows the selected work, docked composer, open details panel, user-facing `Ready for details` status, and explicit browser-preview boundary.

## Remaining native gate

C: had 4.19 GiB available on the latest check, below the shared build coordinator's 5 GiB floor. The Tauri Rust crate and Windows NSIS resource bundle have not compiled in this branch. Native work create, service restart and packaged resource loading remain unverified. The current intake timeline API returns one turn per request, so restoring a long work takes one bounded loopback call per turn. A future backend page-size contract should batch without hiding saved turns. The app uses the CLI/TUI `DECEPTICON_HOME` path; its privacy relies on the existing launcher and WorkStore path/file protection rules, which need native verification. The PR must stay draft until those flows run in the packaged Windows app.

Hosted CI currently has no desktop Tauri build or package lane. The `Rust Quantum` job was skipped for this PR because its change filter does not include `clients/desktop/**`; other jobs triggered by the lockfile and packaging script do not compile this native client. Add a dedicated desktop workflow after the local native build path is proven. Hosted job results cannot substitute for the packaged Windows flow above.

On the initial hosted run, Semgrep failed before scanning because Docker Hub refused the `semgrep/semgrep:latest` pull (invalid registry credentials, then HTTP 429). Docker CLI jobs failed before building because the runner could not pull `moby/buildkit:buildx-stable-1` with its registry credentials. These are runner/registry failures, not source findings or desktop build results; the aggregate CI status failed and was not bypassed.

The work service holds one server lease per `DECEPTICON_HOME`. This host starts its own child and cannot attach to another desktop process's child. On Windows, the single-instance plugin should deliver a second launch to the existing process and restore its window without starting another child. That behavior is source-mapped and lockfile-resolved, but a packaged Windows double launch has not been measured. Native verification must check the window focus and one-child process count before release.
