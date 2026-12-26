//! Mouse reports, separated from typing before keys are parsed. Bracketed paste
//! is opaque: a pasted escape sequence is not a mouse action.

use std::sync::LazyLock;

use regex::Regex;

use crate::ui::Slot;

const PASTE_START: &str = "\u{1b}[200~";
const PASTE_END: &str = "\u{1b}[201~";
const REPORT: &str = "\u{1b}[<";
const LEGACY: &str = "\u{1b}[M";
/// Longest report kept while waiting for the rest.
const MAX_PARTIAL: usize = 64;

static COMPLETE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^\x1b\[<([0-9]+);([0-9]+);([0-9]+)([Mm])").ok());

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseKind {
    Press,
    Release,
    Wheel,
    Move,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MouseEvent {
    pub x: i32,
    pub y: i32,
    pub button: u8,
    pub kind: MouseKind,
    /// Lines to scroll; negative is up.
    pub delta: i32,
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
}

impl MouseEvent {
    /// The position inside the slot's element, if the event is over it.
    pub fn inside(&self, slot: &Slot) -> Option<(i32, i32)> {
        let rect = slot.get()?;
        rect.contains(self.x, self.y)
            .then_some((self.x - rect.x, self.y - rect.y))
    }

    pub fn is_click(&self) -> bool {
        self.kind == MouseKind::Press && self.button == 0
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Packet {
    Text(String),
    Mouse(MouseEvent),
}

#[derive(Debug, Default)]
pub struct MouseDecoder {
    pending: String,
    pasted: bool,
}

fn is_partial_report(data: &str) -> bool {
    let body = data.strip_prefix(REPORT);
    body.is_some_and(|body| body.bytes().all(|ch| ch.is_ascii_digit() || ch == b';'))
        && data.len() < MAX_PARTIAL
}

/// The report at the start of `data` and its length. An impossible position
/// gives no event.
fn report(data: &str) -> Option<(Option<MouseEvent>, usize)> {
    let found = COMPLETE.as_ref()?.captures(data)?;
    let number = |index: usize| found[index].parse::<u32>().ok();
    let position = |index: usize| {
        let position = number(index)?.checked_sub(1)?;
        i32::try_from(position)
            .ok()
            .filter(|value| *value < 100_000)
    };
    let event = || {
        let button = u8::try_from(number(1)?).ok()?;
        let kind = match button {
            button if button & 64 != 0 => MouseKind::Wheel,
            button if button & 32 != 0 => MouseKind::Move,
            _ if &found[4] == "m" => MouseKind::Release,
            _ => MouseKind::Press,
        };
        let step = if button & 1 != 0 { 3 } else { -3 };
        Some(MouseEvent {
            x: position(2)?,
            y: position(3)?,
            button: button & 3,
            kind,
            delta: if kind == MouseKind::Wheel { step } else { 0 },
            shift: button & 4 != 0,
            alt: button & 8 != 0,
            ctrl: button & 16 != 0,
        })
    };
    Some((event(), found[0].len()))
}

impl MouseDecoder {
    /// Whether an unfinished sequence is being held back.
    pub fn is_waiting(&self) -> bool {
        !self.pending.is_empty()
    }

    /// Give up waiting. An unfinished mouse report is dropped.
    pub fn flush(&mut self) -> String {
        let pending = std::mem::take(&mut self.pending);
        if pending.starts_with(REPORT) || pending.starts_with(LEGACY) {
            String::new()
        } else {
            pending
        }
    }

    /// Whether `data` may be the start of a sequence that must stay whole.
    fn is_unfinished(&self, data: &str, marker: &str) -> bool {
        if !data.starts_with('\u{1b}') {
            return false;
        }
        marker.starts_with(data)
            || (!self.pasted
                && (REPORT.starts_with(data)
                    || LEGACY.starts_with(data)
                    || is_partial_report(data)
                    || (data.starts_with(LEGACY) && data.chars().count() < 6)))
    }

    pub fn feed(&mut self, chunk: &str) -> Vec<Packet> {
        let joined = std::mem::take(&mut self.pending) + chunk;
        let mut data = joined.as_str();
        let mut packets = Vec::new();
        let mut text = String::new();
        while let Some(first) = data.chars().next() {
            let marker = if self.pasted { PASTE_END } else { PASTE_START };
            if let Some(rest) = data.strip_prefix(marker) {
                self.pasted = !self.pasted;
                text.push_str(marker);
                data = rest;
                continue;
            }
            if self.is_unfinished(data, marker) {
                self.pending = data.into();
                break;
            }
            if let Some((event, length)) = report(data).filter(|_| !self.pasted) {
                if !text.is_empty() {
                    packets.push(Packet::Text(std::mem::take(&mut text)));
                }
                packets.extend(event.map(Packet::Mouse));
                data = &data[length..];
                continue;
            }
            // Reports from terminals that do not negotiate the modern form.
            if !self.pasted && data.starts_with(LEGACY) {
                let end = data.char_indices().nth(6).map_or(data.len(), |(at, _)| at);
                data = &data[end..];
                continue;
            }
            text.push(first);
            data = &data[first.len_utf8()..];
        }
        if !text.is_empty() {
            packets.push(Packet::Text(text));
        }
        packets
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(text: &str) -> Packet {
        Packet::Text(text.into())
    }

    fn summary(packet: &Packet) -> Option<(i32, i32, MouseKind, i32)> {
        match packet {
            Packet::Mouse(event) => Some((event.x, event.y, event.kind, event.delta)),
            Packet::Text(_) => None,
        }
    }

    #[test]
    fn separates_split_and_joined_reports_from_typing() {
        let mut decoder = MouseDecoder::default();
        assert_eq!(decoder.feed("한글\u{1b}[<0;12;"), [text("한글")]);
        let packets = decoder.feed(
            "6Mtyped\u{1b}[<0;12;6m\u{1b}[<64;12;6M\u{1b}[<65;12;6M\u{1b}[<32;1;1M\u{1b}[<0;0;1M",
        );
        assert_eq!(packets[1], text("typed"));
        let events: Vec<_> = packets.iter().filter_map(summary).collect();
        assert_eq!(
            events,
            [
                (11, 5, MouseKind::Press, 0),
                (11, 5, MouseKind::Release, 0),
                (11, 5, MouseKind::Wheel, -3),
                (11, 5, MouseKind::Wheel, 3),
                (0, 0, MouseKind::Move, 0),
            ]
        );
    }

    #[test]
    fn reads_modifiers() {
        let packets = MouseDecoder::default().feed("\u{1b}[<30;3;4M");
        let Packet::Mouse(event) = &packets[0] else {
            panic!("expected a mouse event")
        };
        assert_eq!(
            (event.button, event.shift, event.alt, event.ctrl),
            (2, true, true, true)
        );
    }

    #[test]
    fn does_not_act_on_pasted_reports_or_eat_arrow_keys() {
        let pasted = "\u{1b}[200~literal\u{1b}[<0;2;2M\u{1b}[201~\u{1b}[A";
        assert_eq!(MouseDecoder::default().feed(pasted), [text(pasted)]);
    }

    #[test]
    fn flushes_a_single_escape_and_drops_unfinished_reports() {
        let mut decoder = MouseDecoder::default();
        assert_eq!(decoder.feed("\u{1b}"), []);
        assert!(decoder.is_waiting());
        assert_eq!(decoder.flush(), "\u{1b}");
        assert_eq!(decoder.feed("\u{1b}[<0;12;"), []);
        assert_eq!(decoder.flush(), "");
        assert_eq!(decoder.feed("\u{1b}[Mabc123"), [text("123")]);
        assert_eq!(decoder.feed("\u{1b}[Ma"), []);
        assert_eq!(decoder.feed("b"), []);
        assert_eq!(decoder.feed("cnext"), [text("next")]);
    }

    #[test]
    fn keeps_the_order_of_typing_and_clicks_in_one_read() {
        let packets = MouseDecoder::default().feed("before\u{1b}[<0;2;2Mafter");
        assert_eq!(
            (&packets[0], &packets[2]),
            (&text("before"), &text("after"))
        );
        assert!(summary(&packets[1]).is_some());
    }
}
