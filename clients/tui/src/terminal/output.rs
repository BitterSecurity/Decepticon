//! Writes frames below the finished output, the way Ink does.

use std::io::{self, Write};

use super::fullscreen::Painter;
use crate::env::Env;
use crate::ui::Frame;

const BEGIN_SYNC: &str = "\x1b[?2026h";
const END_SYNC: &str = "\x1b[?2026l";
const HIDE_CURSOR: &str = "\x1b[?25l";
const SHOW_CURSOR: &str = "\x1b[?25h";
/// Also forgets the lines that scrolled away.
pub(super) const CLEAR_TERMINAL: &str = "\x1b[2J\x1b[3J\x1b[H";

/// `CI` or `CONTINUOUS_INTEGRATION` is on: nothing is redrawn.
pub fn is_in_ci(env: &Env) -> bool {
    let on = |name: &str| {
        env.get(name)
            .is_some_and(|value| value != "0" && value != "false")
    };
    on("CI") || on("CONTINUOUS_INTEGRATION")
}

/// Move up over the live lines and erase them.
fn erase_lines(count: usize) -> String {
    match count {
        0 => String::new(),
        _ => format!("{}\x1b[G", vec!["\x1b[2K"; count].join("\x1b[1A")),
    }
}

/// The live lines at the bottom.
#[derive(Default)]
struct Log {
    text: String,
    /// Includes the empty line after a final line break.
    lines: usize,
}

impl Log {
    fn sync(&mut self, text: &str) {
        self.text = text.into();
        self.lines = text.split('\n').count();
    }
}

/// The terminal's lines; `None` if output is not a terminal.
pub type Rows = Option<usize>;

pub struct Output<W> {
    writer: W,
    ci: bool,
    pub rows: Rows,
    cursor_hidden: bool,
    log: Log,
    /// Everything printed above the live lines.
    history: String,
    last: String,
    last_height: usize,
    /// Set while the alternate screen shows full frames.
    painter: Option<Painter>,
}

impl<W: Write> Output<W> {
    pub fn new(writer: W, rows: Rows, ci: bool) -> Self {
        Self {
            writer,
            ci,
            rows,
            cursor_hidden: false,
            log: Log::default(),
            history: String::new(),
            last: String::new(),
            last_height: 0,
            painter: None,
        }
    }

    /// Write control sequences as they are.
    pub fn raw(&mut self, text: &str) -> io::Result<()> {
        self.writer.write_all(text.as_bytes())?;
        self.writer.flush()
    }

    fn write_synchronized(&mut self, text: &str) -> io::Result<()> {
        if self.rows.is_some() {
            self.raw(&format!("{BEGIN_SYNC}{text}{END_SYNC}"))
        } else {
            self.raw(text)
        }
    }

    /// Show a frame, after `added` lines that stay above it. A full frame on the
    /// alternate screen only writes what changed.
    pub fn render(&mut self, frame: &Frame, added: &str, alternate: bool) -> io::Result<()> {
        let output = frame.lines().join("\n");
        let height = frame.rows.len();
        let full = self.rows.is_some_and(|rows| height >= rows);
        if self.ci {
            self.last = output;
            return if added.is_empty() {
                Ok(())
            } else {
                self.raw(added)
            };
        }
        self.history.push_str(added);
        let shown = if full {
            output.clone()
        } else {
            format!("{output}\n")
        };
        if alternate && full {
            self.paint(frame)?;
            self.log.sync(&shown);
        } else {
            self.painter = None;
            self.write_lines(&output, &shown, added)?;
        }
        self.last = output;
        self.last_height = height;
        Ok(())
    }

    fn paint(&mut self, frame: &Frame) -> io::Result<()> {
        let size = (frame.width, frame.rows.len());
        let painter = self.painter.take().filter(|painter| painter.size() == size);
        let mut painter = match painter {
            Some(painter) => painter,
            None => Painter::new(size)?,
        };
        let changes = painter.paint(frame)?;
        self.painter = Some(painter);
        if changes.is_empty() {
            return Ok(());
        }
        self.write_synchronized(&changes)
    }

    fn write_lines(&mut self, output: &str, shown: &str, added: &str) -> io::Result<()> {
        if self.rows.is_some_and(|rows| self.last_height >= rows) {
            // The live lines filled the screen, so they cannot be erased.
            self.log.sync(shown);
            let all = format!("{CLEAR_TERMINAL}{}{output}", self.history);
            return self.write_synchronized(&all);
        }
        if added.is_empty() && shown == self.log.text {
            return Ok(());
        }
        let hide = if self.hide_cursor() { HIDE_CURSOR } else { "" };
        let erase = erase_lines(self.log.lines);
        self.log.sync(shown);
        self.write_synchronized(&format!("{erase}{added}{hide}{shown}"))
    }

    fn hide_cursor(&mut self) -> bool {
        self.rows.is_some() && !std::mem::replace(&mut self.cursor_hidden, true)
    }

    /// Whether the terminal already shows this frame.
    pub fn is_shown(&self, frame: &Frame) -> bool {
        frame.rows.len() == self.last_height && frame.lines().join("\n") == self.last
    }

    /// The terminal has a new size. A narrower one would leave remains.
    pub fn resize(&mut self, rows: Rows, narrower: bool) -> io::Result<()> {
        self.rows = rows;
        self.painter = None;
        if self.ci || !narrower {
            return Ok(());
        }
        let erase = erase_lines(self.log.lines);
        self.log = Log::default();
        self.last.clear();
        self.raw(&erase)
    }

    /// Something else used the screen: draw the next full frame from scratch.
    pub fn forget_screen(&mut self) {
        self.painter = None;
    }

    /// Leave the live lines and give the cursor back.
    pub fn finish(&mut self) -> io::Result<()> {
        if self.ci {
            let last = format!("{}\n", self.last);
            self.raw(&last)?;
        }
        self.log = Log::default();
        self.cursor_hidden = false;
        if self.rows.is_some() {
            self.raw(SHOW_CURSOR)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::{Level, column, draw, text};

    fn output(rows: Rows, ci: bool) -> Output<Vec<u8>> {
        Output::new(Vec::new(), rows, ci)
    }

    fn frame(lines: &[&str]) -> Frame {
        let lines = lines.iter().map(|line| text(*line));
        draw(column().children(lines), 20, Level::None)
    }

    impl Output<Vec<u8>> {
        fn take(&mut self) -> String {
            String::from_utf8(std::mem::take(&mut self.writer)).expect("text")
        }

        fn show(&mut self, lines: &[&str], added: &str, alternate: bool) -> String {
            self.render(&frame(lines), added, alternate).expect("write");
            self.take()
        }
    }

    #[test]
    fn replaces_the_live_lines_and_keeps_finished_ones() {
        let mut output = output(Some(10), false);
        assert_eq!(
            output.show(&["one", "two"], "", false),
            "\x1b[?2026h\x1b[?25lone\ntwo\n\x1b[?2026l"
        );
        assert_eq!(output.show(&["one", "two"], "", false), "");
        assert_eq!(
            output.show(&["one"], "done\n", false),
            "\x1b[?2026h\x1b[2K\x1b[1A\x1b[2K\x1b[1A\x1b[2K\x1b[Gdone\none\n\x1b[?2026l"
        );
        output.finish().expect("write");
        assert_eq!(output.take(), "\x1b[?25h");
    }

    #[test]
    fn writes_everything_again_after_a_frame_that_filled_the_screen() {
        let mut output = output(Some(2), false);
        output.show(&["first"], "done\n", false);
        let full = output.show(&["one", "two"], "", false);
        assert!(full.ends_with("one\ntwo\x1b[?2026l"), "{full:?}");
        assert_eq!(
            output.show(&["one"], "", false),
            "\x1b[?2026h\x1b[2J\x1b[3J\x1b[Hdone\none\x1b[?2026l"
        );
    }

    #[test]
    fn writes_only_finished_lines_in_ci() {
        let mut output = output(Some(10), true);
        assert_eq!(output.show(&["one"], "done\n", false), "done\n");
        assert_eq!(output.show(&["two"], "", false), "");
        output.finish().expect("write");
        assert_eq!(output.take(), "two\n\x1b[?25h");
        let env = Env::from_pairs([("CI", "false"), ("CONTINUOUS_INTEGRATION", "")]);
        assert!(is_in_ci(&env));
        assert!(!is_in_ci(&Env::from_pairs([("CI", "false")])));
        assert!(!is_in_ci(&Env::from_pairs([("CI", "0")])));
    }

    #[test]
    fn leaves_out_terminal_modes_when_piped() {
        let mut output = output(None, false);
        assert_eq!(output.show(&["one"], "", false), "one\n");
        output.finish().expect("write");
        assert_eq!(output.take(), "");
    }

    #[test]
    fn clears_the_live_lines_when_the_terminal_gets_narrower() {
        let mut output = output(Some(10), false);
        output.show(&["one"], "", false);
        output.resize(Some(8), false).expect("write");
        assert_eq!(output.take(), "");
        output.resize(Some(8), true).expect("write");
        assert_eq!(output.take(), "\x1b[2K\x1b[1A\x1b[2K\x1b[G");
        assert_eq!(
            output.show(&["one"], "", false),
            "\x1b[?2026hone\n\x1b[?2026l"
        );
    }

    #[test]
    fn redraws_only_changes_on_the_alternate_screen() {
        let mut output = output(Some(2), false);
        let first = output.show(&["one", "two"], "", true);
        assert!(first.contains(CLEAR_TERMINAL), "{first:?}");
        assert_eq!(output.show(&["one", "two"], "", true), "");
        let changed = output.show(&["one", "twX"], "", true);
        assert!(
            changed.contains("\x1b[2;3H") && changed.contains('X'),
            "{changed:?}"
        );
        assert!(!changed.contains("tw"), "{changed:?}");
        output.forget_screen();
        assert!(output.show(&["one", "twX"], "", true).contains("twX"));
    }
}
