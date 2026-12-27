//! Terminal output of the launcher: colours, messages and the banner.

pub mod ansi;
mod background;
mod banner;
pub mod form;
pub mod profile;
pub mod style;
pub mod tea;
mod theme;
pub mod widget;

use std::io::{self, IsTerminal, Write};
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::internal::platform::go::{self, Standard};
use ansi::sgr;
use profile::{Environ, Profile};
use style::Style;
pub use theme::{Question, decepticon_theme, form_theme, run_field, run_light_field};

pub const COLOR_GROUND: &str = "#101010";
pub const COLOR_SURFACE: &str = "#1c1c1c";
pub const COLOR_RAISED: &str = "#2a2a2a";
pub const COLOR_BORDER: &str = "#666666";
pub const COLOR_MUTED: &str = "#a0a0a0";
pub const COLOR_TEXT: &str = "#d4d4d4";
pub const COLOR_FOCUS: &str = "#eeeeee";

pub static RED: LazyLock<Style> = LazyLock::new(|| ink("#f4f4f4").bold(true));
pub static GREEN: LazyLock<Style> = LazyLock::new(|| ink("#c4c4c4"));
pub static YELLOW: LazyLock<Style> = LazyLock::new(|| ink("#dedede").bold(true));
pub static CYAN: LazyLock<Style> = LazyLock::new(|| ink("#b8b8b8"));
pub static DIM: LazyLock<Style> = LazyLock::new(|| ink(COLOR_MUTED));
pub static TEXT: LazyLock<Style> = LazyLock::new(|| ink(COLOR_TEXT));
pub static BOLD: LazyLock<Style> = LazyLock::new(|| ink(COLOR_TEXT).bold(true));
pub static BANNER_STYLE: LazyLock<Style> = LazyLock::new(|| ink(COLOR_TEXT));
pub static BANNER_BOLD: LazyLock<Style> = LazyLock::new(|| ink(COLOR_FOCUS).bold(true));

fn ink(color: &str) -> Style {
    Style::new().foreground(color)
}

static DISABLE_MOUSE: AtomicBool = AtomicBool::new(false);

/// Set by the launcher's flag; the terminal client gets its own setting.
pub fn set_disable_mouse(disable: bool) {
    DISABLE_MOUSE.store(disable, Ordering::Relaxed);
}

pub fn disable_mouse() -> bool {
    DISABLE_MOUSE.load(Ordering::Relaxed)
}

const BANNER_FULL_WIDTH: usize = 165;
const BANNER_LOGO_WIDTH: usize = 60;

/// The widest banner that fits the terminal.
pub fn render_banner() -> String {
    banner_for(term_width())
}

fn banner_for(columns: usize) -> String {
    if columns >= BANNER_FULL_WIDTH {
        return BANNER_STYLE.render(banner::FULL);
    }
    if columns >= BANNER_LOGO_WIDTH {
        let name = BANNER_BOLD.render("       D E C E P T I C O N");
        return format!("{}\n{name}", BANNER_STYLE.render(banner::LOGO));
    }
    BANNER_BOLD.render("D E C E P T I C O N")
}

fn term_width() -> usize {
    match stdout_columns() {
        Some(columns) if columns > 0 => columns,
        _ => 80,
    }
}

#[cfg(unix)]
fn stdout_columns() -> Option<usize> {
    let size = rustix::termios::tcgetwinsize(io::stdout()).ok()?;
    Some(size.ws_col.into())
}

#[cfg(not(unix))]
fn stdout_columns() -> Option<usize> {
    if !io::stdout().is_terminal() {
        return None;
    }
    let (columns, _) = crossterm::terminal::size().ok()?;
    Some(columns.into())
}

pub fn success(message: &str) {
    println(&GREEN.render(&format!("✓ {message}")));
}

pub fn warning(message: &str) {
    println(&YELLOW.render(&format!("⚠ {message}")));
}

pub fn error(message: &str) {
    println(&RED.render(&format!("✗ {message}")));
}

pub fn info(message: &str) {
    println(&CYAN.render(&format!("● {message}")));
}

pub fn dim_text(message: &str) {
    println(&DIM.render(message));
}

/// Writes one line in the launcher's ink to standard output.
pub fn println(line: &str) {
    printf(&format!("{line}\n"));
}

/// Writes already formatted text in the launcher's ink to standard output.
pub fn printf(text: &str) {
    // Output that cannot be written must not stop the launcher, as in Go.
    let _ = NeutralWriter::stdout().write_all(text.as_bytes());
}

/// Writes text that other programs read, without any ink.
pub fn print_raw(text: &str) {
    // As in `printf`.
    let _ = go::stdout().write_all(text.as_bytes());
}

/// Gives unstyled output of other programs the same ink as launcher messages.
pub struct NeutralWriter<W> {
    writer: W,
    terminal: bool,
}

impl<W: Write> NeutralWriter<W> {
    /// For a writer that is not a terminal.
    #[cfg(test)]
    pub fn new(writer: W) -> Self {
        NeutralWriter {
            writer,
            terminal: false,
        }
    }
}

impl NeutralWriter<Standard<io::Stdout>> {
    pub fn stdout() -> Self {
        NeutralWriter {
            terminal: io::stdout().is_terminal(),
            writer: go::stdout(),
        }
    }
}

impl NeutralWriter<Standard<io::Stderr>> {
    pub fn stderr() -> Self {
        NeutralWriter {
            terminal: io::stderr().is_terminal(),
            writer: go::stderr(),
        }
    }
}

impl<W: Write> Write for NeutralWriter<W> {
    fn write(&mut self, chunk: &[u8]) -> io::Result<usize> {
        let profile = Profile::detect(self.terminal, &Environ::current());
        self.writer.write_all(&profile.apply(&in_text_ink(chunk)))?;
        self.writer.flush()?;
        Ok(chunk.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.writer.flush()
    }

    /// Formats first, because every separate write is styled on its own.
    fn write_fmt(&mut self, args: std::fmt::Arguments<'_>) -> io::Result<()> {
        self.write_all(args.to_string().as_bytes())
    }
}

/// Styles each line on its own. Works on bytes because other programs may
/// write anything, also half a character per chunk.
fn in_text_ink(chunk: &[u8]) -> Vec<u8> {
    let styled = TEXT.render("");
    let start = styled.strip_suffix(sgr::RESET).unwrap_or(&styled);
    let mut out = Vec::with_capacity(chunk.len() + 2 * styled.len());
    for (index, line) in chunk.split(|&byte| byte == b'\n').enumerate() {
        if index > 0 {
            out.push(b'\n');
        }
        out.extend_from_slice(start.as_bytes());
        for &byte in line {
            match byte {
                b'\t' => out.extend_from_slice(b"    "),
                _ => out.push(byte),
            }
        }
        out.extend_from_slice(sgr::RESET.as_bytes());
    }
    out
}

#[cfg(test)]
mod tests;
