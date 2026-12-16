# Windows desktop Works package: local verification

## Scope

This record covers the native packaging source and local attempts for the proposed Windows Works preview. The package contains the Rust work server and the Tauri UI; it does not connect intake, model chat, RoE approval, findings, a run, or an OpenShell sandbox. The existing HTTP loopback transport has an unresolved child-exit/port-rebind race; installed-app use does not close that security boundary.

## Source checks

- Tauri 2.12.6 `icon --fit contain` converted the existing Decepticon PNG into `clients/desktop/src-tauri/icons/icon.ico`; generated ICO SHA-256 `035BCA2FB9B4E12F15D718DA314788DFA57E218726729304326924AE34B6039F`.
- PowerShell parser accepted `scripts/desktop/package-windows.ps1` with zero syntax errors.
- Native Windows `node.exe` kept the UNC worktree as `process.cwd()` and its adjacent `npm-cli.js` resolved the `@decepticon/desktop` workspace. The script uses these direct Node calls to avoid `npm.cmd` resetting a UNC cwd.
- Rust format, Tauri JSON parsing and `git diff --check` passed after formatting.
- `cargo +1.100 check --locked --manifest-path clients/desktop/src-tauri/Cargo.toml` entered the shared build slot and compiled dependencies, but was stopped with exit 130 before checking the local crate when C: fell to 4.3 GiB. This is incomplete, not a pass. Its partial shared cache was preserved.

## Build and package measurements

Pending. No Windows package command or installer was produced at this head. The planned command is `bash /home/catow/.local/bin/with-build-slot --windows-package /path/to/scripts/desktop/package-windows.ps1`. The native Windows `cargo.exe` path is `C:\Users\catow\.cargo\bin\cargo.exe`, the intended target is `C:\Users\catow\AppData\Local\decepticon-quantum-target`, and `rustc -vV` host plus build exit, installer path/hash and installed Works flow still need measurement. Do not label a portable executable as an NSIS installer.

At the start, C: had 4.91 GiB free and WSL had 752 GiB free. The shared build coordinator requires 5 GiB on C:. Lossless NTFS compression of generated Windows Cargo `debug/incremental` and `debug/build` directories raised C: to 5.003 GiB; no cache, source or user data was deleted. The incomplete Linux check grew the WSL VHDX on C:, leaving 4.291 GiB free. Packaging was withheld because it needs more headroom. These source changes are not yet merge-ready or a download.
