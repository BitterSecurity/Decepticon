# Decepticon desktop work shell

This Tauri app attaches to the protected local Rust `work_server` for the same Decepticon home. When no service is running, it starts one and keeps its loopback bootstrap secret in the native host. The screen lists saved works, creates one from the first message, and appends later intake turns. The current OSS runtime does not yet answer intake turns or authorize a run. Pending messages are shown as saved, not as assistant activity.

The native app uses the same absolute `DECEPTICON_HOME` as the CLI and TUI, or `~/.decepticon` when it is unset. The renderer cannot choose another home or access the private service token. `npm run dev -w clients/desktop` opens a clearly labelled browser preview with tab-local test data. It does not read native work.

On Windows, the single-instance callback shows, restores, and focuses the existing `main` window when Decepticon is launched again. The Work host can also attach to a service already owned by CLI or TUI. The Windows double-launch and child-count flow still needs a packaged-app check. The browser preview has separate tab-local behavior.

`npm run typecheck -w clients/desktop` checks the renderer. On Windows, run `scripts/desktop/package-windows.ps1`. The script builds the current Rust `work_server`, bundles it as a Tauri resource and prints the NSIS artifact directory. Native packaging and the create/reopen flow must pass before this app can be called ready.

Screen source: the desktop visual baseline supplies the detached toolbar, compact expandable rail, one glass workspace, centered identity, 750 px chat column, docked composer, focus return and narrow details panel. The optional right panel is 248–292 px. Chat and work state still go through `src/work-api.ts` and the local Rust work service. The glass component retains its MIT notice in `src/glass/LICENSE`. Agent avatar definitions retain the open-bot-avatar MIT notice in `src/assets/avatars/LICENSE.open-bot-avatar`. The lake photographs come from Decepticon SaaS with their own [attribution](src/assets/backgrounds/ATTRIBUTION.md). No private reference name, brand asset, companion art, or private path is included. SaaS is not the base UI.

For native development, build `work_server` from `runtime/quantum-agent` and set `DECEPTICON_DESKTOP_WORK_SERVER` to its absolute path before running Tauri. The packaged release ignores that override and uses the bundled resource.
