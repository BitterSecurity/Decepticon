# Windows native caption on the current Work shell

Base: `origin/main` `98141e9b636ae7605b38f44c3e7e2804a36550e5`.

The Windows Tauri overlay removes system decorations from the main window. The existing SaaS lake toolbar now reserves a drag region and displays native minimize, maximize or restore, and close buttons. `WindowCaption` owns window state and commands; the Work screen owns chat and layout. The buttons are absent from the browser preview because the renderer checks both Tauri and Windows. The capability grants only the main window the commands and resize event permissions used here, including `core:window:allow-is-maximized` that was missing from the earlier #1567 implementation.

## Local checks

- `npm ci --ignore-scripts --offline`: passed; 229 packages added, npm audit reported 0 vulnerabilities.
- `npm run typecheck -w @decepticon/desktop`: passed.
- Parsed both Tauri configuration files and the default capability as JSON. Verified matching `main` labels, `decorations: false`, all seven required permissions, and `windows: ["main"]`: passed.
- `git diff --check`: passed.

These checks do not establish native button behavior. The exact-head Windows NSIS package must be built and installed, then dragging, minimize, maximize, restore, close, Work creation and reopening must be exercised. Browser preview rendering should also confirm that native controls stay absent outside Tauri.
