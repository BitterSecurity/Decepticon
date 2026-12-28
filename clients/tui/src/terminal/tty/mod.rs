//! The terminal device: size, raw mode, input and stop signals.

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;
#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code, reason = "only Windows needs it"))]
mod windows_keys;

use std::io::IsTerminal;

#[cfg(unix)]
pub use unix::{Device, die, print_size};
#[cfg(windows)]
pub use windows::{Device, die, print_size};

use crate::env::Env;

/// What the device reports.
#[derive(Debug)]
pub enum Event {
    Input(Vec<u8>),
    Resized,
    /// A signal that ends the client.
    Stop(i32),
}

pub fn is_terminal() -> (bool, bool) {
    (
        std::io::stdin().is_terminal(),
        std::io::stdout().is_terminal(),
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TerminalSize {
    /// What components use.
    pub columns: usize,
    pub rows: usize,
    /// How wide lines may get.
    pub layout: usize,
    /// Output is a terminal of this size.
    pub known: bool,
}

/// The size of the terminal, or an estimate when output goes elsewhere.
pub fn measure(env: &Env) -> TerminalSize {
    if let Some((columns, rows)) = print_size() {
        return TerminalSize {
            columns,
            rows,
            layout: if columns == 0 { fallback(env) } else { columns },
            known: true,
        };
    }
    TerminalSize {
        columns: 80,
        rows: 24,
        layout: fallback(env),
        known: false,
    }
}

/// Columns when output is not a terminal.
fn fallback(env: &Env) -> usize {
    let number = |name: &str| {
        let value = env.non_empty(name)?;
        crate::ui::leading_number(crate::js::trim_start(&value))
    };
    if let (Some(columns), Some(_)) = (number("COLUMNS"), number("LINES")) {
        return columns as usize;
    }
    crossterm::terminal::size().map_or(80, |(columns, _)| columns.into())
}
