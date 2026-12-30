# Decepticon desktop work shell

For UI development, see the [web-first desktop development and component research guide](../../docs/development/desktop-web-first.md).

This Tauri app attaches to the protected local Rust `work_server` for the same Decepticon home. When no service is running, it starts one and keeps its loopback bootstrap secret in the native host. The screen lists saved works, creates one from the first message, and appends later intake turns. Once a model is connected, `work_server` answers intake turns. The app cannot approve an RoE or start a run yet. Without a model, pending messages are shown as saved, not as assistant activity.

## Connect a model

Open Settings, enter an OpenAI-compatible server URL and model ID, then choose **Test and save**. LM Studio, Ollama, OpenAI and OpenRouter addresses are suggested. The API key is optional for a server on this device, and remote servers require HTTPS. The app sends one short request and saves the settings only if the model answers. The running service then uses the new model without a restart and sends failed messages again, including those in other engagements.

The settings and key are stored in `state/model` under the Decepticon home, readable only by your account. The key is not shown again or sent to the renderer, and a blank key is reused only for the same server URL. To set a model without the app, pass the request on standard input:

```bash
echo '{"base_url":"http://127.0.0.1:1234/v1","model":"your-model"}' | work_server --save-model --home /absolute/decepticon/home
```

This connection is used for scoping chat only. It does not configure OpenShell or engagement runs.

The native app uses the same absolute `DECEPTICON_HOME` as the CLI and TUI, or `~/.decepticon` when it is unset. The renderer cannot choose another home or access the private service token. `npm run dev -w clients/desktop` opens a clearly labelled browser preview with tab-local test data. It does not read native work.

On Windows, the single-instance callback shows, restores, and focuses the existing `main` window when Decepticon is launched again. The Work host can also attach to a service already owned by CLI or TUI. The Windows double-launch and child-count flow still needs a packaged-app check. The browser preview has separate tab-local behavior.

`npm run typecheck -w clients/desktop` checks the renderer. On Windows, run `scripts/desktop/package-windows.ps1`. The script builds the current Rust `work_server`, bundles it as a Tauri resource and prints the NSIS artifact directory. On macOS, run `scripts/desktop/package-macos.sh`. That script builds the same `work_server`, produces `Decepticon OSS Desktop.app` with `--bundles app`, and copies `work_server` into the app resources. The default Tauri `bundle.targets` remains `["nsis"]` for Windows. Native packaging and the create/reopen flow must pass before this app can be called ready.

Screen source: the desktop visual baseline supplies the detached toolbar with a sidebar-panel control and File, Edit, View and Help, compact expandable rail, one glass workspace, centered companion identity with a mascot-side back control, 750 px chat column, docked composer, focus return and narrow details panel. On macOS the native traffic lights stay, with an overlay title bar, and the welcome greeting stays on two lines under the centered Manul skink companion. Application icons (taskbar, shortcut, bundle) are generated from the chosen black-square Decepticon mark via `tauri icon`; the desktop shell does not show that mark inside the product UI. The optional right panel is 248–292 px. Chat and work state still go through `src/work-api.ts` and the local Rust work service. The glass component retains its MIT notice in `src/glass/LICENSE`. Agent avatar definitions retain the open-bot-avatar MIT notice in `src/assets/avatars/LICENSE.open-bot-avatar`. The habitat scene and lake photographs have their own [attribution](src/assets/backgrounds/ATTRIBUTION.md). SaaS is not the base UI.

For native development, run `npm run tauri:dev` from `clients/desktop`. It builds `work_server` from `runtime/quantum-agent`, sets `DECEPTICON_DESKTOP_WORK_SERVER`, and starts `tauri dev`. In debug builds the shell also probes `$CARGO_TARGET_DIR` or `target/debug/work_server` if that variable is unset. The packaged release ignores overrides and uses the bundled resource.

macOS window chrome follows Manul `src/desktop/main.tsx`: native traffic lights in the system title bar (no overlay title bar), in-app toolbar with navigation controls only, and an empty `desktop-titlebar-notifications` host hidden until needed. Windows uses undecorated chrome with the custom caption pill.
