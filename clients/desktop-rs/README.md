# Decepticon Rust Desktop

This directory is a standalone Cargo workspace for the Dioxus Desktop client.
It contains three crates:

- `decepticon-ui-api`: typed local `work_server` client and attach/spawn lifecycle.
- `decepticon-ui-state`: UI state and refresh/polling policy.
- `decepticon-ui`: Dioxus Desktop window and presentation.

The desktop client uses the current user's `DECEPTICON_HOME`, or
`~/.decepticon` when the variable is unset. The home path must be absolute.
In a debug build it locates `work_server` through
`DECEPTICON_DESKTOP_WORK_SERVER`, a bundled resource, or
`$CARGO_TARGET_DIR/debug/work_server` (falling back to the repository's
`target/debug/work_server`). Release builds use a bundled resource.

## Platform requirements

Rust builds and links the native WebView supplied by the platform:

| Platform | Required development components |
| --- | --- |
| Linux | GTK 3, WebKitGTK 4.1, JavaScriptCoreGTK 4.1, libsoup 3, X11 development headers, `pkg-config`, and a C/C++ toolchain. On Debian/Ubuntu: `build-essential pkg-config libgtk-3-dev libwebkit2gtk-4.1-dev libjavascriptcoregtk-4.1-dev libsoup-3.0-dev libxdo-dev libayatana-appindicator3-dev librsvg2-dev`. This workspace was built with GTK 3.24, WebKitGTK 2.52, and libsoup 3.6. |
| macOS | Xcode Command Line Tools and a native Rust toolchain. Dioxus Desktop uses the system WebKit framework. |
| Windows | Visual Studio Build Tools with the MSVC C++ workload and Windows SDK, a native MSVC Rust toolchain, and the WebView2 Runtime. |

## Build and run

Build the existing service using the repository's Rust build wrapper:

```sh
scripts/dev-rust.sh build --locked --bin work_server
```

Then point the debug app at that build and run it from the repository root:

```sh
export DECEPTICON_DESKTOP_WORK_SERVER="$(scripts/dev-rust.sh --print-target-dir)/debug/work_server"
cargo run --manifest-path clients/desktop-rs/Cargo.toml -p decepticon-ui
```

On Linux, Dioxus Desktop needs the system GTK and WebKitGTK development
libraries. The application itself and its UI logic are Rust; the embedded CSS
only supplies layout, colors, and system light/dark styling.

For a command-line service smoke check that uses the same API client and
attach/spawn lifecycle without opening a window:

```sh
export DECEPTICON_DESKTOP_WORK_SERVER="$(scripts/dev-rust.sh --print-target-dir)/debug/work_server"
cargo run --manifest-path clients/desktop-rs/Cargo.toml -p decepticon-ui -- --smoke-check
```

The command creates a unique temporary Decepticon home, checks intake status,
then creates and provisions a work, posts one turn when provisioning succeeds,
and confirms the turn is returned by the intake timeline. It also reads the
current execution intent and treats an absent intent as the expected “no run
yet” state. If intake is not configured, the service blocks provisioning; the
smoke check verifies that the created work has no execution intent and reports
that expected backend limitation. It removes the temporary home afterward and
prints only the connection mode, pre-existing work count, and intake/run
availability. It never prints the bootstrap token.

The API crate also has a real-service smoke test. With `work_server` built as
above, run:

```sh
DECEPTICON_DESKTOP_WORK_SERVER="$(scripts/dev-rust.sh --print-target-dir)/debug/work_server" \
  cargo test --locked --manifest-path clients/desktop-rs/Cargo.toml \
  -p decepticon-ui-api real_work_server_spawn_and_list_smoke_when_binary_is_configured
```

It uses a temporary home, verifies attach and spawn plus `GET /v1/works`, then
checks intake status. With a configured engine it also creates and provisions
a work, sends one turn, and reads it back from the timeline. If intake is
unconfigured, the test verifies that provisioning is blocked with
`needs_attention`, confirms there is no current execution intent, and reports
that the full flow requires onboarding.

## Package a portable app

The workspace lockfile does not include `cargo-bundle` or `cargo-packager`, and
`dx` is not installed in the supported build environment. Packaging scripts use
Cargo to build the release UI and existing `work_server`, then create portable
archives without another bundler:

```sh
# Linux: tar.gz containing decepticon-ui and resources/work_server
clients/desktop-rs/scripts/package-linux.sh

# macOS: .app bundle with Contents/Resources/work_server, zipped for delivery
clients/desktop-rs/scripts/package-macos.sh
# macOS path/tool preflight (does not cross-compile)
clients/desktop-rs/scripts/package-macos.sh --check

# Windows PowerShell: portable ZIP containing decepticon-ui.exe and resources/work_server.exe
powershell -ExecutionPolicy Bypass -File clients/desktop-rs/scripts/package-windows.ps1
# Windows path/tool preflight (does not cross-compile)
powershell -ExecutionPolicy Bypass -File clients/desktop-rs/scripts/package-windows.ps1 -Check
```

Each script builds `work_server` before the Dioxus UI and writes the archive to
`clients/desktop-rs/dist/` by default. Linux and macOS scripts accept an output
directory as their first argument. The Windows script accepts `-OutDir` and
`-TargetDir`. Extract the Linux or Windows archive and run its UI executable;
the macOS archive contains `Decepticon Desktop.app`. The app resolves the
bundled server beside the executable under `resources/` (or
`Contents/Resources/` inside the macOS app) and does not use `PATH`.

To package for another platform, run its script on a native build host. These
archives are unsigned; platform signing and notarization are not part of this
step.

## Final status

The Rust desktop client includes the work list, new-engagement flow, intake
timeline, execution view, read-only settings, and portable package scripts. The
local service is resolved and started or attached automatically. Intake and
execution timelines poll while open and focused, back off while idle, and pause
when the window loses focus. The composers submit with Enter; Shift+Enter adds a
line. The intake composer starts focused; Tab proceeds through Send and then the
keyboard-focusable timeline. Escape leaves the current form or detail screen.
Errors appear inline.

The service API has no configuration-write route, so provider/model setup stays
in `decepticon onboard`. It also has no execution-question answer route, so
execution question controls remain read-only. The OSS service may leave intake
turns pending; the UI labels this without inventing a reply. Authorization and
scope confirmation signals remain blocking banners.

Linux packaging was built and launched from an extracted archive outside the
source tree, and the packaged `work_server` spawn smoke check passed. The macOS
and Windows scripts have path/tool preflight modes, but their full builds and
launches still need native host verification. All portable archives are
unsigned; signing and notarization are not included. The existing
`work_server` implementation is unchanged.
