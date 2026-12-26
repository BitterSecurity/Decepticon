use std::io::Write as _;

use chrono::{Local, SecondsFormat};

use crate::internal::platform::go::quote;

/// Writes daemon events to standard error in the `key=value` form of Go's
/// `slog.TextHandler`, which `run/opscontrol.pid.log` readers already parse.
#[derive(Debug, Clone, Copy, Default)]
pub struct Logger;

impl Logger {
    pub fn info(self, message: &str, fields: &[(&str, &str)]) {
        write(&format_line("INFO", message, fields));
    }

    pub fn warn(self, message: &str, fields: &[(&str, &str)]) {
        write(&format_line("WARN", message, fields));
    }

    pub fn error(self, message: &str, fields: &[(&str, &str)]) {
        write(&format_line("ERROR", message, fields));
    }
}

/// Go's logger drops write errors too: a closed log must not stop the daemon.
fn write(line: &str) {
    drop(std::io::stderr().lock().write_all(line.as_bytes()));
}

pub fn format_line(level: &str, message: &str, fields: &[(&str, &str)]) -> String {
    let time = Local::now().to_rfc3339_opts(SecondsFormat::Millis, true);
    let mut line = format!("time={time} level={level} msg={}", value(message));
    for (key, text) in fields {
        line.push_str(&format!(" {key}={}", value(text)));
    }
    line.push('\n');
    line
}

fn value(text: &str) -> String {
    let quoted = quote(text);
    // Backslashes alone do not force quotes; everything else that escapes does.
    let plain = quoted[1..quoted.len() - 1].replace("\\\\", "\\") == text;
    let separated = text.chars().any(|c| c.is_whitespace() || c == '=');
    if text.is_empty() || separated || !plain || text.contains('\u{fffd}') {
        return quoted;
    }
    text.to_owned()
}
