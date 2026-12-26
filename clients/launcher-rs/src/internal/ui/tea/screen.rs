//! Draws views on the terminal and undoes its settings afterwards.

use std::io::{self, IsTerminal, Write};

use super::View;
use crate::internal::ui::ansi::truncate;
use crate::internal::ui::profile::{Environ, Profile};

const HIDE_CURSOR: &str = "\x1b[?25l";
const SHOW_CURSOR: &str = "\x1b[?25h";
const PASTE_ON: &str = "\x1b[?2004h";
const PASTE_OFF: &str = "\x1b[?2004l";
const FOCUS_ON: &str = "\x1b[?1004h";
const FOCUS_OFF: &str = "\x1b[?1004l";
const MOUSE_ON: &str = "\x1b[?1002h\x1b[?1006h";
const MOUSE_OFF: &str = "\x1b[?1002l\x1b[?1003l\x1b[?1006l";
const ALT_SCREEN_ON: &str = "\x1b[?1049h";
const ALT_SCREEN_OFF: &str = "\x1b[?1049l";
/// Kitty keyboard protocol: tells apart keys such as esc and alt.
const KEYS_ON: &str = "\x1b[=1;1u";
const KEYS_OFF: &str = "\x1b[=0;1u";
const ERASE_BELOW: &str = "\x1b[J";
const RESET: &str = "\x1b[0m";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Output {
    Stdout,
    Stderr,
}

pub struct Screen {
    out: Box<dyn Write>,
    terminal: bool,
    profile: Profile,
    last: Option<View>,
    /// Lines of the last frame.
    lines: usize,
    width: usize,
    height: usize,
}

impl Screen {
    pub fn open(output: Output) -> io::Result<Self> {
        let (out, terminal): (Box<dyn Write>, bool) = match output {
            Output::Stdout => (Box::new(io::stdout()), io::stdout().is_terminal()),
            Output::Stderr => (Box::new(io::stderr()), io::stderr().is_terminal()),
        };
        let mut screen = Screen {
            out,
            terminal,
            profile: Profile::detect(terminal, &Environ::current()),
            last: None,
            lines: 0,
            width: 0,
            height: 0,
        };
        screen.measure()?;
        Ok(screen)
    }

    /// Asks the terminal for its size. Output that is no terminal has none.
    pub fn measure(&mut self) -> io::Result<(i64, i64)> {
        if self.terminal {
            let (width, height) = crossterm::terminal::size()?;
            self.resize(i64::from(width), i64::from(height));
        }
        Ok((self.width as i64, self.height as i64))
    }

    pub fn resize(&mut self, width: i64, height: i64) {
        let size = (
            usize::try_from(width).unwrap_or(0),
            usize::try_from(height).unwrap_or(0),
        );
        if size != (self.width, self.height) {
            (self.width, self.height) = size;
            if let Some(last) = &mut self.last {
                // Makes the next draw differ from what is on the screen.
                last.content = "\0".to_string();
            }
        }
    }

    pub fn draw(&mut self, view: View) -> io::Result<()> {
        if self.last.as_ref() == Some(&view) {
            return Ok(());
        }
        let mut frame = String::new();
        self.switch_modes(&view, &mut frame);
        let lines = self.fit(&view.content);
        if view.alt_screen {
            frame.push_str("\x1b[H");
        } else {
            self.move_to_first_line(&mut frame);
        }
        frame.push_str(ERASE_BELOW);
        frame.push_str(&lines.join("\r\n"));
        frame.push_str(RESET);
        // Behind the last column some terminals would wrap the line.
        frame.push('\r');
        self.lines = lines.len();
        self.last = Some(view);
        self.write(&frame)
    }

    /// The part of the content that the terminal has room for. The first lines
    /// go when there are too many.
    fn fit(&self, content: &str) -> Vec<String> {
        let lines: Vec<&str> = content.split('\n').collect();
        let hidden = lines.len().saturating_sub(self.height.max(1));
        let shown = lines[hidden..].iter();
        shown.map(|line| truncate(line, self.width, "")).collect()
    }

    fn move_to_first_line(&self, frame: &mut String) {
        if self.lines > 1 {
            frame.push_str(&format!("\x1b[{}A", self.lines - 1));
        }
    }

    fn switch_modes(&self, view: &View, frame: &mut String) {
        let last = self.last.as_ref();
        if last.is_none() {
            frame.push_str(if view.alt_screen { ALT_SCREEN_ON } else { "" });
            frame.push_str(HIDE_CURSOR);
            frame.push_str(PASTE_ON);
            frame.push_str(KEYS_ON);
        }
        let mut switch = |wanted: bool, active: Option<bool>, on: &str, off: &str| {
            if wanted != active.unwrap_or(false) {
                frame.push_str(if wanted { on } else { off });
            }
        };
        let focus = last.map(|view| view.report_focus);
        switch(view.report_focus, focus, FOCUS_ON, FOCUS_OFF);
        switch(view.mouse, last.map(|v| v.mouse), MOUSE_ON, MOUSE_OFF);
    }

    fn write(&mut self, text: &str) -> io::Result<()> {
        if !self.terminal {
            return Ok(());
        }
        self.out.write_all(&self.profile.apply(text.as_bytes()))?;
        self.out.flush()
    }

    /// Leaves the cursor at the start of the last line, which it clears.
    pub fn close(&mut self) -> io::Result<()> {
        let Some(last) = self.last.take() else {
            return Ok(());
        };
        let mut text = String::from(KEYS_OFF);
        if last.alt_screen {
            text.push_str(ALT_SCREEN_OFF);
        } else {
            text.push_str(ERASE_BELOW);
        }
        text.push_str(SHOW_CURSOR);
        text.push_str(PASTE_OFF);
        text.push_str(if last.report_focus { FOCUS_OFF } else { "" });
        text.push_str(if last.mouse { MOUSE_OFF } else { "" });
        self.write(&text)
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        // Only an early exit gets here with a view; nothing else can be done
        // when the terminal is gone.
        let _ = self.close();
    }
}
