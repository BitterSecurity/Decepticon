# Windows chat work preview package

Two Tauri 2.12 packaging shapes were considered:

1. `bundle.externalBin` names a sidecar with a Windows target-triple suffix. This suits the shell sidecar API, but our native host already owns a `tokio::process::Command` and framed stdin/stdout pipes.
2. `bundle.resources` maps the exact freshly built `work_server.exe` into the installer. The host resolves `work_server.exe` with Tauri's resource path API, then starts it through its existing owned-child stdio path.

Use the resource map. The PowerShell packaging script builds the Windows server, creates a temporary Tauri config overlay for that executable, and asks Tauri for one NSIS installer. It uses the existing `red.decepticon.oss.desktop` identity. A debug-only `DECEPTICON_WORK_SERVER_BIN` override remains for native tests and local development. The native host uses the bounded pipe protocol; the standalone loopback server remains for CLI/TUI clients.

This package is a local Works preview: the first message creates a durable work and its paths can be prepared. The saved first message can be reopened. Scope intake, model chat, RoE approval, findings, runs, OpenShell sandboxes, and optional tools are not connected. The older Soundwave session preview is unavailable in the installed app because its legacy server is not bundled.
