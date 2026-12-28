//! Splits raw terminal input into keys and mouse events.

use std::time::Duration;

use tokio::time::Instant;

use super::mouse::{MouseDecoder, MouseEvent, Packet};

const ESCAPE: char = '\u{1b}';
/// How long an unfinished sequence may take before it counts as typed.
const FLUSH_DELAY: Duration = Duration::from_millis(25);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Input {
    /// One key sequence, or a run of plain text.
    Key(String),
    Mouse(MouseEvent),
}

enum Sequence {
    /// Ends before this offset.
    Complete(usize),
    Unfinished,
    /// Not a control sequence.
    Other,
}

/// `CSI` or `SS3` at `start`, after `prefix` escapes.
fn control_sequence(input: &[u8], start: usize, prefix: usize) -> Sequence {
    match input.get(start + prefix) {
        None => Sequence::Unfinished,
        Some(b'[') => csi(input, start + prefix + 1),
        Some(b'O') => match input.get(start + prefix + 1) {
            None => Sequence::Unfinished,
            Some(0x40..=0x7e) => Sequence::Complete(start + prefix + 2),
            Some(_) => Sequence::Other,
        },
        Some(_) => Sequence::Other,
    }
}

fn csi(input: &[u8], payload: usize) -> Sequence {
    for (index, byte) in input.iter().enumerate().skip(payload) {
        match byte {
            0x20..=0x3f => {}
            // Function keys such as `ESC [ [ A`.
            b'[' if index == payload => {}
            0x40..=0x7e => return Sequence::Complete(index + 1),
            _ => return Sequence::Other,
        }
    }
    Sequence::Unfinished
}

/// Where the sequence starting at `start` ends; `None` if input is missing.
fn sequence_end(input: &str, start: usize) -> Option<usize> {
    let bytes = input.as_bytes();
    let next = input[start + 1..].chars().next()?;
    match control_sequence(bytes, start, 1) {
        Sequence::Complete(end) => return Some(end),
        Sequence::Unfinished => return None,
        Sequence::Other => {}
    }
    if next != ESCAPE {
        return Some(start + 1 + next.len_utf8());
    }
    match control_sequence(bytes, start, 2) {
        Sequence::Complete(end) => Some(end),
        Sequence::Unfinished => None,
        Sequence::Other => Some(start + 2),
    }
}

/// Split text into plain runs and escape sequences. An unfinished sequence at
/// the end is one more entry: Ink waits for it only until its next turn.
fn split_keys(input: &str) -> Vec<String> {
    let mut keys = Vec::new();
    let mut index = 0;
    while index < input.len() {
        let escape = input[index..].find(ESCAPE);
        let start = escape.map_or(input.len(), |offset| index + offset);
        if start > index {
            keys.push(input[index..start].to_owned());
        }
        if start == input.len() {
            break;
        }
        index = sequence_end(input, start).unwrap_or(input.len());
        keys.push(input[start..index].to_owned());
    }
    keys
}

/// Collects bytes into characters across reads.
#[derive(Debug, Default)]
struct Utf8(Vec<u8>);

impl Utf8 {
    fn push(&mut self, bytes: &[u8]) -> String {
        self.0.extend_from_slice(bytes);
        let mut text = String::new();
        let mut rest = self.0.as_slice();
        loop {
            let error = match std::str::from_utf8(rest) {
                Ok(valid) => {
                    text.push_str(valid);
                    rest = &[];
                    break;
                }
                Err(error) => error,
            };
            let (valid, tail) = rest.split_at(error.valid_up_to());
            text.push_str(&String::from_utf8_lossy(valid));
            rest = tail;
            let Some(length) = error.error_len() else {
                break;
            };
            text.push(char::REPLACEMENT_CHARACTER);
            rest = &rest[length..];
        }
        self.0 = rest.to_vec();
        text
    }
}

#[derive(Debug, Default)]
pub struct InputReader {
    utf8: Utf8,
    mouse: MouseDecoder,
    flush_at: Option<Instant>,
}

impl InputReader {
    pub fn read(&mut self, bytes: &[u8]) -> Vec<Input> {
        let packets = self.mouse.feed(&self.utf8.push(bytes));
        self.flush_at = self
            .mouse
            .is_waiting()
            .then(|| Instant::now() + FLUSH_DELAY);
        let mut inputs = Vec::new();
        for packet in packets {
            match packet {
                Packet::Text(text) => inputs.extend(split_keys(&text).into_iter().map(Input::Key)),
                Packet::Mouse(event) => inputs.push(Input::Mouse(event)),
            }
        }
        inputs
    }

    /// When a held back sequence must be taken as typed.
    pub fn deadline(&self) -> Option<Instant> {
        self.flush_at
    }

    pub fn tick(&mut self, now: Instant) -> Vec<Input> {
        if self.flush_at.is_none_or(|at| at > now) {
            return Vec::new();
        }
        self.flush_at = None;
        split_keys(&self.mouse.flush())
            .into_iter()
            .map(Input::Key)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(inputs: Vec<Input>) -> Vec<String> {
        let key = |input| match input {
            Input::Key(key) => key,
            Input::Mouse(event) => format!("{event:?}"),
        };
        inputs.into_iter().map(key).collect()
    }

    #[tokio::test(start_paused = true)]
    async fn waits_shortly_for_the_rest_of_an_escape_sequence() {
        let mut reader = InputReader::default();
        assert_eq!(keys(reader.read(b"a\x1b")), ["a"]);
        let deadline = reader.deadline().expect("deadline");
        assert_eq!(keys(reader.tick(Instant::now())), [""; 0]);
        assert_eq!(keys(reader.tick(deadline)), ["\u{1b}"]);
        assert_eq!(reader.deadline(), None);
        assert_eq!(keys(reader.read(b"\x1b")), [""; 0]);
        assert_eq!(keys(reader.read(b"[A")), ["\u{1b}[A"]);
    }

    #[tokio::test]
    async fn joins_characters_split_across_reads() {
        let mut reader = InputReader::default();
        let bytes = "한".as_bytes();
        assert_eq!(keys(reader.read(&bytes[..2])), [""; 0]);
        assert_eq!(keys(reader.read(&bytes[2..])), ["한"]);
        assert_eq!(keys(reader.read(b"x\xffy")), ["x\u{fffd}y"]);
    }
}
