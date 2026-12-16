# macOS desktop Works package: local verification

## Scope

`scripts/desktop/package-macos.sh` packages the same local Works preview as
[the Windows package](chat-work-windows-package-20261216.md) using the
[resource-map design](../design/chat-work-windows-package.md): it builds
`work_server` through `scripts/dev-rust.sh`, maps that exact binary to
`Contents/Resources/work_server` with a temporary Tauri config overlay, and
asks Tauri for one `.app` bundle. The native host already resolves
`work_server` (no `.exe`) from Tauri resources on non-Windows hosts, so no Rust
change is needed.

The checked-in `icons/icon.png` is a 1000×180 banner and the bundle config
lists only `icon.ico`. The script derives `icon.icns` at package time with
`tauri icon --fit contain`, the same step that produced `icon.ico`, so no
generated icon is committed. The Tauri CLI rewrites dependency feature lists in
`src-tauri/Cargo.toml` during a build; the script restores the original file on
exit.

The bundle is ad-hoc signed by the linker only. It is not signed with a
Developer ID, notarized, or published. Intake, model chat, RoE approval,
findings, runs and sandboxes remain unconnected, as on Windows.

**Known macOS gap:** `work_server` implements work path provisioning only for
Linux and Windows (`runtime/quantum-agent/src/work_store/provisioning/`). On
macOS, `provision_filesystem` returns `UnsupportedPublication` ("atomic
no-replace directory publication is unavailable"), which the stdio service
reports as `storage_error`. A macOS app can create, list and reopen a work and
its first message, but cannot prepare that work's private paths. Packaging does
not change this; it needs a reviewed macOS provisioning implementation.

## Environment

macOS 27.2.1 on Apple Silicon, Rust 1.100.1 (`aarch64-apple-darwin`),
Node.js 26.7.0, tauri-cli 2.12.6, branch base `d677068d`
(`feat/desktop-glass-workspace`).

## Results

- `bash -n` accepted the script. An unknown argument prints usage and exits 2.
- A first release run built the bundle but exited 127 on an unquoted `.app`
  path in the final check; that was fixed. The script also originally ran
  `dev-rust.sh` from the caller's directory, which would build `work_server`
  from whichever checkout the caller was in; it now changes to its own
  repository first.
- Release run, invoked by absolute path from `/` and again from a different
  checkout of the repository: exit 0 in 84 s and 81 s with a warm shared Cargo
  target, and Cargo compiled `runtime/quantum-agent` from this worktree. The bundle
  contains `Contents/MacOS/decepticon-oss-desktop`,
  `Contents/Resources/work_server` and `Contents/Resources/icon.icns`. The
  bundled `work_server` is byte-identical to the freshly built shared-target
  binary.
- `--preview` run: exit 0. The debug bundle under
  `target/debug/bundle/macos` has the same layout, and its `work_server` is
  byte-identical to the shared-target debug binary.
- After each run `git status` showed no change to tracked files, and the
  temporary directory was removed.
- The packaged app, launched with an isolated `DECEPTICON_HOME`, opened to
  the "Connect your workspace" settings screen. The UI flow past that screen
  needs a model endpoint and key and was not exercised.
- Host unit tests (`cargo test --locked` in `clients/desktop/src-tauri`):
  6 passed, 2 ignored.
- The ignored real-child test `real_child_stdio_flow_and_pipe_lifetime`, run
  with `DECEPTICON_WORK_SERVER_BIN` set to the bundled
  `Contents/Resources/work_server`: create, get, list and first-message
  requests succeeded over the stdio pipes; the following `Provision` request
  failed with `storage_error`, so the test fails on macOS. Re-running with a
  symlink-free `TMPDIR` gave the same result. The `UnsupportedPublication`
  cause comes from reading the provisioning source; the child's stderr line
  was not captured.
- `shellcheck` was not installed locally and did not run. No hosted CI ran for
  this record.
