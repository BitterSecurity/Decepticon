//! Reads the desktop clipboard through the same helper programs as the Go
//! launcher.

use crate::internal::platform::go;

#[cfg(target_os = "macos")]
fn helper() -> Option<(&'static str, &'static [&'static str])> {
    Some(("pbpaste", &[]))
}

#[cfg(all(unix, not(target_os = "macos")))]
fn helper() -> Option<(&'static str, &'static [&'static str])> {
    let wayland = !go::getenv("WAYLAND_DISPLAY").is_empty();
    if wayland && go::look_path("wl-copy").is_ok() && go::look_path("wl-paste").is_ok() {
        return Some(("wl-paste", &["--no-newline"]));
    }
    let helpers: [(&str, &[&str]); 3] = [
        ("xclip", &["-out", "-selection", "clipboard"]),
        ("xsel", &["--output", "--clipboard"]),
        ("termux-clipboard-get", &[]),
    ];
    helpers
        .into_iter()
        .find(|(program, _)| go::look_path(program).is_ok())
}

/// The Windows console inserts the clipboard itself.
#[cfg(not(unix))]
fn helper() -> Option<(&'static str, &'static [&'static str])> {
    None
}

/// The clipboard text, or `None` when no helper could read it.
pub fn read() -> Option<String> {
    let (program, args) = helper()?;
    let output = go::Command::new(program, args).output(&go::Context::background());
    output.result.ok()?;
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}
