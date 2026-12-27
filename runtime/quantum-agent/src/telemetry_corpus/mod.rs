//! The operator's tools for the masked trajectory corpus: export from PostHog,
//! the redaction gate in front of training, and the usage dashboard.
//!
//! Ports of `export_corpus.py`, `redact_corpus.py` and `build_dashboard.py` in
//! `telemetry-gateway`. They run on the operator's machine, never in the agent.

pub mod dashboard;
pub mod export;
mod http;
pub mod redact;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::io;
use std::sync::LazyLock;

use fancy_regex::Regex;
use quantum_agent_harness::prelude::Fail;

use crate::cli::Console;
use crate::python_object::error_line;
use crate::python_text::regex;
use crate::python_tool::os_error;

const POSTHOG: &str = "https://us.posthog.com";

/// The arguments of this process.
pub fn arguments() -> Vec<String> {
    std::env::args_os()
        .skip(1)
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect()
}

/// The environment of this process.
pub fn environment() -> HashMap<String, String> {
    std::env::vars_os()
        .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
        .collect()
}

/// The exit code. An error becomes one line where Python prints a traceback.
fn finish(result: Result<u8, Fail>, console: &mut Console<'_>) -> io::Result<u8> {
    match result {
        Ok(code) => Ok(code),
        Err(error) => {
            writeln!(console.err, "{}", error_line(&error))?;
            Ok(1)
        }
    }
}

/// The value of a decimal digit in any script, all of which Python reads as
/// numbers. Unicode puts the digits of a script in a row from zero to nine.
fn decimal_digit(ch: char) -> Option<u32> {
    static DECIMAL: LazyLock<Regex> = LazyLock::new(|| regex(r"\A\d\z"));
    let is_decimal = |ch: char| {
        DECIMAL
            .is_match(ch.encode_utf8(&mut [0; 4]))
            .unwrap_or(false)
    };
    if ch.is_ascii() || !is_decimal(ch) {
        return ch.to_digit(10);
    }
    let before = (0..u32::from(ch)).rev();
    let row = before.take_while(|code| char::from_u32(*code).is_some_and(is_decimal));
    u32::try_from(row.count() % 10).ok()
}

fn written(result: io::Result<()>) -> Result<(), Fail> {
    result.map_err(os_error)
}
