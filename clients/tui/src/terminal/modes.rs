//! Switches between the inline view and the full screen, and mouse reports.

use crate::env::Env;

pub const ENTER: &str = "\x1b[?1049h\x1b[H";
pub const LEAVE: &str = "\x1b[?1049l";
pub const MOUSE_ON: &str = "\x1b[?1000h\x1b[?1002h\x1b[?1006h";
pub const MOUSE_OFF: &str = "\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l";

/// What the user chose.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Modes {
    /// Both input and output are a terminal that understands sequences.
    supported: bool,
    fullscreen: bool,
    pub mouse: bool,
}

impl Modes {
    pub fn new(env: &Env, is_terminal: bool) -> Self {
        let supported = is_terminal && env.text("TERM") != "dumb";
        Self {
            supported,
            fullscreen: supported && env.text("DECEPTICON_TUI") != "inline",
            mouse: env.text("DECEPTICON_MOUSE") != "0",
        }
    }

    pub fn is_supported(&self) -> bool {
        self.supported
    }

    pub fn is_fullscreen(&self) -> bool {
        self.supported && self.fullscreen
    }

    pub fn set_fullscreen(&mut self, on: bool) {
        self.fullscreen = on;
    }

    pub fn name(&self) -> &'static str {
        if self.is_fullscreen() {
            "fullscreen"
        } else {
            "inline"
        }
    }

    /// Whether clicks and the wheel reach the screen.
    pub fn takes_mouse(&self) -> bool {
        self.is_fullscreen() && self.mouse
    }

    /// The sequences that bring the terminal from `old` (`None` at the start)
    /// to these modes.
    pub fn change_from(&self, old: Option<Modes>) -> String {
        let was = old.is_some_and(|old| old.is_fullscreen());
        let is = self.is_fullscreen();
        let mouse = if self.mouse { MOUSE_ON } else { MOUSE_OFF };
        match (was, is) {
            (false, true) => format!("{ENTER}{mouse}"),
            (true, false) => format!("{MOUSE_OFF}{LEAVE}{MOUSE_OFF}"),
            (true, true) if old.is_some_and(|old| old.mouse != self.mouse) => {
                format!("{MOUSE_OFF}{mouse}")
            }
            _ => String::new(),
        }
    }

    /// Hand the terminal to another program.
    pub fn suspend(&self) -> String {
        if !self.supported {
            return String::new();
        }
        let leave = if self.is_fullscreen() { LEAVE } else { "" };
        format!("{MOUSE_OFF}\x1b[?25h{leave}")
    }

    /// Take the terminal back.
    pub fn resume(&self) -> String {
        if !self.supported {
            return String::new();
        }
        let enter = if self.is_fullscreen() { ENTER } else { "" };
        let mouse = if self.takes_mouse() { MOUSE_ON } else { "" };
        format!("{enter}{mouse}\x1b[?25l\x1b[?2004h")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn modes(name: &str, value: &str) -> Modes {
        Modes::new(&Env::from_pairs([(name, value)]), true)
    }

    #[test]
    fn starts_in_fullscreen_unless_told_otherwise() {
        assert_eq!(modes("A", "").name(), "fullscreen");
        assert!(modes("A", "").takes_mouse());
        assert_eq!(modes("DECEPTICON_TUI", "inline").name(), "inline");
        assert!(!modes("DECEPTICON_MOUSE", "0").takes_mouse());
        assert!(!modes("TERM", "dumb").is_supported());
        let mut piped = Modes::new(&Env::default(), false);
        piped.set_fullscreen(true);
        assert_eq!(piped.name(), "inline");
        assert_eq!((piped.suspend(), piped.resume()), Default::default());
    }

    #[test]
    fn writes_the_sequences_of_each_change() {
        let full = modes("A", "");
        let (mut inline, mut quiet) = (full, full);
        inline.set_fullscreen(false);
        quiet.mouse = false;
        assert_eq!(full.change_from(None), format!("{ENTER}{MOUSE_ON}"));
        assert_eq!(quiet.change_from(None), format!("{ENTER}{MOUSE_OFF}"));
        assert_eq!(inline.change_from(None), "");
        assert_eq!(full.change_from(Some(full)), "");
        assert_eq!(
            quiet.change_from(Some(full)),
            format!("{MOUSE_OFF}{MOUSE_OFF}")
        );
        assert_eq!(
            full.change_from(Some(quiet)),
            format!("{MOUSE_OFF}{MOUSE_ON}")
        );
        assert_eq!(
            inline.change_from(Some(full)),
            format!("{MOUSE_OFF}{LEAVE}{MOUSE_OFF}")
        );
        assert_eq!(full.suspend(), format!("{MOUSE_OFF}\x1b[?25h{LEAVE}"));
        assert_eq!(
            full.resume(),
            format!("{ENTER}{MOUSE_ON}\x1b[?25l\x1b[?2004h")
        );
        assert_eq!(quiet.resume(), format!("{ENTER}\x1b[?25l\x1b[?2004h"));
        assert_eq!(inline.suspend(), format!("{MOUSE_OFF}\x1b[?25h"));
        assert_eq!(inline.resume(), "\x1b[?25l\x1b[?2004h");
    }
}
