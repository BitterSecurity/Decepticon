//! Turns one key sequence into Ink's key fields and input text.

use std::sync::LazyLock;

use regex::{Captures, Regex};

use super::Key;

type Pattern = LazyLock<Option<Regex>>;

static META: Pattern = LazyLock::new(|| Regex::new(r"^\x1b([a-zA-Z0-9])$").ok());
static FUNCTION: Pattern = LazyLock::new(|| {
    Regex::new(r"^\x1b+(O|N|\[|\[\[)(?:([0-9]+)(?:;([0-9]+))?([~^$])|(?:1;)?([0-9]+)?([a-zA-Z]))")
        .ok()
});
static KITTY: Pattern = LazyLock::new(|| {
    Regex::new(r"^\x1b\[([0-9]+)(?:;([0-9]+)(?::([0-9]+))?(?:;([0-9:]+))?)?u$").ok()
});
static KITTY_SPECIAL: Pattern =
    LazyLock::new(|| Regex::new(r"^\x1b\[([0-9]+);([0-9]+):([0-9]+)([A-Za-z~])$").ok());

/// The keys the client tells apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Name {
    Up,
    Down,
    Left,
    Right,
    PageUp,
    PageDown,
    Home,
    End,
    Enter,
    Escape,
    Tab,
    Backspace,
    Delete,
    /// A known key without a meaning here, such as F1.
    Other,
}

fn letter_name(letter: &str) -> Option<Name> {
    Some(match letter {
        "A" => Name::Up,
        "B" => Name::Down,
        "C" => Name::Right,
        "D" => Name::Left,
        "F" => Name::End,
        "H" => Name::Home,
        "E" | "P" | "Q" | "R" | "S" => Name::Other,
        _ => return None,
    })
}

fn number_name(number: &str) -> Option<Name> {
    Some(match number {
        "3" => Name::Delete,
        "5" => Name::PageUp,
        "6" => Name::PageDown,
        "7" => Name::Home,
        "8" => Name::End,
        "2" | "11" | "12" | "13" | "14" | "15" | "17" | "18" | "19" | "20" | "21" | "23" | "24" => {
            Name::Other
        }
        _ => return None,
    })
}

/// The key for a sequence without its leading escapes, and whether the sequence
/// itself means Shift or Ctrl.
fn function_name(code: &str) -> (Option<Name>, bool, bool) {
    let body = &code[1..];
    let plain = |name| (name, false, false);
    match code {
        "[1~" => return plain(Some(Name::Home)),
        "[4~" => return plain(Some(Name::End)),
        "[[5~" => return plain(Some(Name::PageUp)),
        "[[6~" => return plain(Some(Name::PageDown)),
        "[[A" | "[[B" | "[[C" | "[[D" | "[[E" => return plain(Some(Name::Other)),
        "[Z" => return (Some(Name::Tab), true, false),
        // Only the SS3 form of F1 to F4 is known.
        "[P" | "[Q" | "[R" | "[S" => return plain(None),
        _ => {}
    }
    let rxvt = matches!(body, "a" | "b" | "c" | "d" | "e");
    if rxvt && !code.starts_with('N') {
        let ss3 = code.starts_with('O');
        return (letter_name(&body.to_uppercase()), !ss3, ss3);
    }
    if code.starts_with('O') || code.starts_with('[') && body.len() == 1 {
        return plain(letter_name(body));
    }
    let number = body.trim_end_matches(['~', '$', '^']);
    let name = number_name(number).filter(|_| code.starts_with('['));
    let modified = name.filter(|_| number.len() == 1);
    match code.chars().last() {
        Some('$') => (modified, modified.is_some(), false),
        Some('^') => (modified, false, modified.is_some()),
        _ => plain(name),
    }
}

/// A key before Ink's `useInput` cleans its text up.
#[derive(Default)]
struct Parsed {
    name: Option<Name>,
    ctrl: bool,
    shift: bool,
    meta: bool,
    input: String,
}

fn number(found: &Captures<'_>, index: usize) -> Option<u32> {
    let text = found.get(index)?.as_str();
    Some(text.parse().unwrap_or(u32::MAX))
}

fn modifiers(parsed: &mut Parsed, value: Option<u32>) {
    let bits = value.map_or(0, |value| value.saturating_sub(1));
    parsed.shift = bits & 1 != 0;
    parsed.meta = bits & (2 | 32) != 0;
    parsed.ctrl = bits & 4 != 0;
}

fn text_of(code: u32) -> String {
    char::from_u32(code).map_or_else(|| "?".into(), String::from)
}

/// Kitty keyboard protocol: `CSI code ; modifiers : type ; text u`.
fn kitty(sequence: &str) -> Option<Parsed> {
    let found = KITTY.as_ref()?.captures(sequence)?;
    let mut parsed = Parsed::default();
    // An impossible code point is an empty key press.
    let code = number(&found, 1)?;
    if char::from_u32(code).is_none() {
        return Some(parsed);
    }
    modifiers(&mut parsed, number(&found, 2));
    let text = found.get(4).map(|text| {
        let codes = text.as_str().split(':');
        codes
            .map(|code| code.parse().map_or_else(|_| "?".into(), text_of))
            .collect::<String>()
    });
    let printable = |default: String| text.clone().unwrap_or(default);
    match code {
        13 => {
            parsed.name = Some(Name::Enter);
            parsed.input = printable("\r".into());
        }
        27 => parsed.name = Some(Name::Escape),
        9 => parsed.name = Some(Name::Tab),
        127 => parsed.name = Some(Name::Delete),
        8 => parsed.name = Some(Name::Backspace),
        57358..=57363 | 57376..=57454 => parsed.name = Some(Name::Other),
        1..=26 if parsed.ctrl => parsed.input = text_of(code + 96),
        1..=26 => {}
        code => parsed.input = printable(text_of(code)),
    }
    Some(parsed)
}

/// Keys that keep their old sequence with an event type added.
fn kitty_special(sequence: &str) -> Option<Parsed> {
    let found = KITTY_SPECIAL.as_ref()?.captures(sequence)?;
    let name = match &found[4] {
        "~" => number_name(found[1].trim_start_matches('0')),
        letter => letter_name(letter),
    };
    let mut parsed = Parsed {
        name: Some(name?),
        ..Parsed::default()
    };
    modifiers(&mut parsed, number(&found, 2));
    Some(parsed)
}

fn function_key(sequence: &str, found: &Captures<'_>) -> Parsed {
    let part = |index| found.get(index).map_or("", |part| part.as_str());
    let code = format!("{}{}{}{}", part(1), part(2), part(4), part(6));
    let (name, shift, ctrl) = function_name(&code);
    let modifier = number(found, 3).or_else(|| number(found, 5)).unwrap_or(1);
    // `(modifier || 1) - 1`
    let bits = modifier.max(1) - 1;
    let ctrl = ctrl || bits & 4 != 0;
    let known = name.is_some();
    Parsed {
        name,
        ctrl,
        shift: shift || bits & 1 != 0,
        meta: bits & 10 != 0 || sequence.starts_with("\u{1b}\u{1b}"),
        // The original crashes on an unknown key with Ctrl; ignore it instead.
        input: if known || ctrl {
            String::new()
        } else {
            sequence.into()
        },
    }
}

fn legacy(sequence: &str) -> Parsed {
    let escaped = sequence.len() == 2 && sequence.starts_with('\u{1b}');
    let named = |name| Parsed {
        name: Some(name),
        meta: escaped,
        ..Parsed::default()
    };
    match sequence {
        "\r" | "\u{1b}\r" => Parsed {
            input: sequence.into(),
            ..named(Name::Enter)
        },
        "\t" => named(Name::Tab),
        "\u{8}" | "\u{1b}\u{8}" => named(Name::Backspace),
        "\u{7f}" | "\u{1b}\u{7f}" => named(Name::Delete),
        "\u{1b}" | "\u{1b}\u{1b}" => Parsed {
            input: sequence.into(),
            ..named(Name::Escape)
        },
        "\n" => Parsed {
            input: "\n".into(),
            ..Parsed::default()
        },
        _ => legacy_text(sequence, escaped),
    }
}

fn legacy_text(sequence: &str, escaped: bool) -> Parsed {
    let control = sequence.bytes().next().filter(|_| sequence.len() == 1);
    if let Some(byte @ 0..=0x1a) = control {
        return Parsed {
            ctrl: true,
            input: text_of(u32::from(byte) + 96),
            ..Parsed::default()
        };
    }
    let found = FUNCTION
        .as_ref()
        .and_then(|pattern| pattern.captures(sequence));
    let meta = META.as_ref().is_some_and(|meta| meta.is_match(sequence));
    if let Some(found) = found.filter(|_| !meta) {
        return function_key(sequence, &found);
    }
    Parsed {
        meta: meta || (escaped && sequence.ends_with(' ')),
        input: sequence.into(),
        ..Parsed::default()
    }
}

/// The text and meaning of one sequence, as `useInput` reports them.
pub fn parse_keypress(sequence: &str) -> (String, Key) {
    let parsed = kitty(sequence)
        .or_else(|| kitty_special(sequence))
        .unwrap_or_else(|| legacy(sequence));
    let is = |name| parsed.name == Some(name);
    let input = parsed.input.strip_prefix('\u{1b}').unwrap_or(&parsed.input);
    let upper = matches!(input.as_bytes(), [b'A'..=b'Z']);
    let key = Key {
        up: is(Name::Up),
        down: is(Name::Down),
        left: is(Name::Left),
        right: is(Name::Right),
        page_up: is(Name::PageUp),
        page_down: is(Name::PageDown),
        home: is(Name::Home),
        end: is(Name::End),
        enter: is(Name::Enter),
        escape: is(Name::Escape),
        ctrl: parsed.ctrl,
        shift: parsed.shift || upper,
        tab: is(Name::Tab),
        backspace: is(Name::Backspace),
        delete: is(Name::Delete),
        meta: parsed.meta || is(Name::Escape),
    };
    (input.into(), key)
}
