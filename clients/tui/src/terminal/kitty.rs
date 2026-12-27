//! Asks known terminals for the keyboard protocol that tells more keys apart.

use std::time::Duration;

use tokio::time::Instant;

use super::output::is_in_ci;
use crate::env::Env;

pub const QUERY: &str = "\x1b[?u";
pub const ENABLE: &str = "\x1b[>1u";
pub const DISABLE: &str = "\x1b[<u";
const PATIENCE: Duration = Duration::from_millis(200);

enum Reply {
    /// Ends before this offset.
    Complete(usize),
    /// More may follow.
    Partial,
    None,
}

/// `ESC [ ? digits u` at the start.
fn reply(bytes: &[u8]) -> Reply {
    let Some(rest) = bytes.strip_prefix(b"\x1b[?") else {
        return Reply::None;
    };
    let digits = rest.iter().take_while(|byte| byte.is_ascii_digit()).count();
    match rest.get(digits) {
        _ if digits == 0 => Reply::None,
        None => Reply::Partial,
        Some(b'u') => Reply::Complete(digits + 4),
        Some(_) => Reply::None,
    }
}

/// Input without replies and without an unfinished one at the end.
fn without_replies(bytes: &[u8]) -> Vec<u8> {
    let mut kept = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        match reply(&bytes[index..]) {
            Reply::Complete(length) => index += length,
            Reply::Partial => break,
            Reply::None => {
                kept.push(bytes[index]);
                index += 1;
            }
        }
    }
    kept
}

/// Holds input back until the terminal replied or time is up.
#[derive(Debug, Default)]
pub struct KittyProbe {
    held: Vec<u8>,
    until: Option<Instant>,
}

impl KittyProbe {
    /// Whether this terminal is worth asking.
    pub fn is_supported(env: &Env) -> bool {
        let program = env.text("TERM_PROGRAM");
        !is_in_ci(env)
            && (env.get("KITTY_WINDOW_ID").is_some()
                || env.text("TERM") == "xterm-kitty"
                || program == "WezTerm"
                || program == "ghostty")
    }

    pub fn start(&mut self) {
        self.until = Some(Instant::now() + PATIENCE);
    }

    /// Input to handle now, and whether the terminal replied.
    pub fn feed(&mut self, bytes: Vec<u8>) -> (Vec<u8>, bool) {
        if self.until.is_none() {
            return (bytes, false);
        }
        self.held.extend(bytes);
        let mut starts = 0..self.held.len();
        if !starts.any(|start| matches!(reply(&self.held[start..]), Reply::Complete(_))) {
            return (Vec::new(), false);
        }
        (self.stop(), true)
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.until
    }

    /// Give up when time is up, and return what was typed meanwhile.
    pub fn tick(&mut self, now: Instant) -> Vec<u8> {
        if self.until.is_none_or(|until| until > now) {
            return Vec::new();
        }
        self.stop()
    }

    fn stop(&mut self) -> Vec<u8> {
        self.until = None;
        without_replies(&std::mem::take(&mut self.held))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asks_only_known_terminals() {
        let supported =
            |name: &str, value: &str| KittyProbe::is_supported(&Env::from_pairs([(name, value)]));
        assert!(supported("KITTY_WINDOW_ID", ""));
        assert!(supported("TERM", "xterm-kitty"));
        assert!(supported("TERM_PROGRAM", "WezTerm"));
        assert!(supported("TERM_PROGRAM", "ghostty"));
        assert!(!supported("TERM_PROGRAM", "iTerm.app"));
        let ci = Env::from_pairs([("TERM", "xterm-kitty"), ("CI", "1")]);
        assert!(!KittyProbe::is_supported(&ci));
    }

    #[test]
    fn removes_the_reply_and_keeps_typed_text() {
        let mut probe = KittyProbe::default();
        assert_eq!(probe.feed(b"a".into()), (b"a".into(), false));
        probe.start();
        assert_eq!(probe.feed(b"x\x1b[?1".into()), (Vec::new(), false));
        assert_eq!(probe.feed(b"uy".into()), (b"xy".into(), true));
        assert_eq!(probe.deadline(), None);
        assert_eq!(probe.feed(b"z".into()), (b"z".into(), false));
    }

    #[test]
    fn gives_up_without_a_reply() {
        let mut probe = KittyProbe::default();
        probe.start();
        probe.feed(b"ab\x1b[A\x1b[?12".into());
        let until = probe.deadline().expect("deadline");
        assert_eq!(probe.tick(until - Duration::from_millis(1)), b"");
        assert_eq!(probe.tick(until), b"ab\x1b[A");
        assert_eq!(probe.deadline(), None);
    }
}
