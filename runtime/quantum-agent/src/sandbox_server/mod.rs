//! The daemon that runs inside the sandbox: commands, tmux sessions and file
//! transfer over HTTP. `sandbox::client` is its caller.
//!
//! Commands are not confined here. They run with the daemon's own rights, and
//! with its environment, because the sandbox around it is the boundary. Only
//! file transfer is limited, to the workspace.

mod app;
mod bridge;
pub(crate) mod files;
mod jobs;
mod kernel;
pub(crate) mod managed;
mod output;
pub(crate) mod process;
mod tmux;
mod wait;
pub(crate) mod workspace;

use std::io::Write;

pub use app::{Config, serve};
pub use bridge::bridge;
pub use managed::{managed_config, start_managed};

/// Stops caller text from forging a log line.
pub(crate) fn safe_log(text: &str) -> String {
    text.replace('\r', "\\r").replace('\n', "\\n")
}

/// Logs to stderr. Unlike `eprintln!`, a closed or full log is no panic.
pub(crate) fn log_line(text: &str) {
    if writeln!(std::io::stderr(), "decepticon-sandbox: {text}").is_err() {
        // There is no other place to report to.
    }
}

/// Python `base64.b64decode(text)`, which skips foreign characters. Padding only
/// counts after the last digit. `None` when the data is incomplete.
pub(crate) fn decode_base64_lenient(text: &str) -> Option<Vec<u8>> {
    if !text.is_ascii() {
        return None;
    }
    let mut digits = String::new();
    let mut padding = 0;
    for ch in text.chars() {
        if ch == '=' {
            padding += 1;
        } else if ch.is_ascii_alphanumeric() || matches!(ch, '+' | '/') {
            digits.push(ch);
            padding = 0;
        }
    }
    let complete = match digits.len() % 4 {
        0 => true,
        1 => false,
        rest => rest + padding >= 4,
    };
    complete.then(|| decode_digits(&digits))?
}

/// Python `base64.b64decode(text, validate=True)`.
fn decode_base64_strict(text: &str) -> Option<Vec<u8>> {
    let digits = text.trim_end_matches('=');
    let padding = text.len() - digits.len();
    let complete = padding == (4 - digits.len() % 4) % 4;
    complete.then(|| decode_digits(digits))?
}

fn decode_digits(digits: &str) -> Option<Vec<u8>> {
    use base64::Engine;
    use base64::engine::DecodePaddingMode;
    use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig};
    // Python ignores bits left over in the last digit.
    let config = GeneralPurposeConfig::new()
        .with_decode_allow_trailing_bits(true)
        .with_decode_padding_mode(DecodePaddingMode::RequireNone);
    GeneralPurpose::new(&base64::alphabet::STANDARD, config)
        .decode(digits)
        .ok()
}

#[cfg(test)]
pub(crate) mod reaper;
#[cfg(test)]
mod tests;
