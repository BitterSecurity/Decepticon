//! Escape sequences inside styled text: stripping, sanitizing and tokenizing
//! exactly as Ink and its text libraries do.

use unicode_segmentation::UnicodeSegmentation;

pub const RESET: &str = "\x1b[0m";
pub const LINK_PREFIX: &str = "\x1b]8;";
pub const LINK_END: &str = "\x1b]8;;\x07";

/// The code that ends an SGR parameter, as listed by `ansi-styles`.
pub fn closing(code: u32) -> Option<u32> {
    Some(match code {
        0 => 0,
        1 | 2 => 22,
        3 => 23,
        4 => 24,
        7 => 27,
        8 => 28,
        9 => 29,
        53 => 55,
        30..=37 | 90..=97 => 39,
        40..=47 | 100..=107 => 49,
        _ => return None,
    })
}

pub fn is_closing(code: u32) -> bool {
    matches!(code, 0 | 22..=24 | 27..=29 | 39 | 49 | 55)
}

pub fn sgr(code: u32) -> String {
    format!("\x1b[{code}m")
}

/// Leading decimal digits, like `parseInt(text, 10)`.
pub fn leading_number(text: &str) -> Option<u32> {
    let end = text
        .find(|ch: char| !ch.is_ascii_digit())
        .unwrap_or(text.len());
    text[..end].parse().ok()
}

fn has_control(text: &str) -> bool {
    text.chars()
        .any(|ch| ch == '\x1b' || ('\u{80}'..='\u{9f}').contains(&ch))
}

/// Length of the string sequence that starts at `text`, after its introducer.
fn string_end(text: &str, start: usize, bell: bool) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut chars = text[start..].char_indices();
    while let Some((offset, ch)) = chars.next() {
        let index = start + offset;
        match ch {
            '\x07' if bell => return Some(index + 1),
            '\u{9c}' => return Some(index + ch.len_utf8()),
            // Tmux doubles escapes inside a payload.
            '\x1b' if bytes.get(index + 1) == Some(&0x1b) => {
                chars.next();
            }
            '\x1b' if bytes.get(index + 1) == Some(&b'\\') => return Some(index + 2),
            _ => {}
        }
    }
    None
}

/// End of a CSI body and whether it is a plain SGR sequence.
fn csi_end(text: &str, start: usize) -> Option<(usize, bool)> {
    let bytes = text.as_bytes();
    let count = |from: usize, low: u8, high: u8| {
        let tail = bytes.get(from..).unwrap_or_default();
        tail.iter()
            .take_while(|byte| (low..=high).contains(*byte))
            .count()
    };
    let parameters = count(start, 0x30, 0x3f);
    let intermediates = count(start + parameters, 0x20, 0x2f);
    let end = start + parameters + intermediates;
    let last = *bytes.get(end)?;
    let plain = bytes[start..start + parameters]
        .iter()
        .all(|byte| byte.is_ascii_digit() || matches!(byte, b':' | b';'));
    (0x40..=0x7e)
        .contains(&last)
        .then_some((end + 1, last == b'm' && intermediates == 0 && plain))
}

/// What to do with the control sequence at the start of `text`.
enum Control {
    Keep(usize),
    Drop(usize),
    /// Malformed: everything from here on is dropped.
    Truncate,
}

fn string_control(text: &str, start: usize, osc: bool) -> Control {
    match string_end(text, start, osc) {
        Some(end) if osc => Control::Keep(end),
        Some(end) => Control::Drop(end),
        None => Control::Truncate,
    }
}

fn csi_control(text: &str, start: usize) -> Control {
    match csi_end(text, start) {
        Some((end, true)) => Control::Keep(end),
        Some((end, false)) => Control::Drop(end),
        None => Control::Truncate,
    }
}

fn escape_control(text: &str) -> Control {
    let bytes = text.as_bytes();
    match bytes.get(1) {
        None => Control::Truncate,
        Some(b'[') => csi_control(text, 2),
        Some(b']') => string_control(text, 2, true),
        Some(b'P' | b'^' | b'_' | b'X') => string_control(text, 2, false),
        Some(_) => {
            let intermediates = bytes[1..]
                .iter()
                .take_while(|byte| (0x20..=0x2f).contains(*byte))
                .count();
            match bytes.get(1 + intermediates) {
                Some(0x30..=0x7e) => Control::Drop(2 + intermediates),
                _ if intermediates > 0 => Control::Truncate,
                _ => Control::Drop(1),
            }
        }
    }
}

fn control(text: &str, first: char) -> Option<Control> {
    Some(match first {
        '\x1b' => escape_control(text),
        '\u{9b}' => csi_control(text, 2),
        '\u{9d}' => string_control(text, 2, true),
        '\u{90}' | '\u{98}' | '\u{9e}' | '\u{9f}' => string_control(text, 2, false),
        '\u{80}'..='\u{9f}' => Control::Drop(2),
        _ => return None,
    })
}

/// Keep colors and links; drop every sequence that would move the cursor or
/// otherwise conflict with the layout.
pub fn sanitize(text: &str) -> String {
    if !has_control(text) {
        return text.into();
    }
    let mut output = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(first) = rest.chars().next() {
        let consumed = match control(rest, first) {
            None => {
                output.push(first);
                first.len_utf8()
            }
            Some(Control::Keep(end)) => {
                output.push_str(&rest[..end]);
                end
            }
            Some(Control::Drop(end)) => end,
            Some(Control::Truncate) => break,
        };
        rest = &rest[consumed..];
    }
    output
}

/// `strip-ansi`.
pub fn strip(text: &str) -> String {
    use std::sync::LazyLock;
    static ANSI: LazyLock<Option<regex::Regex>> = LazyLock::new(|| {
        regex::Regex::new(
            "(?:\x1b\\][\\s\\S]*?(?:\x07|\x1b\\\\|\u{9c}))|[\x1b\u{9b}][\\[\\]()#;?]*(?:[0-9]{1,4}(?:[;:][0-9]{0,4})*)?[0-9A-PR-TZcf-nq-uy=><~]",
        )
        .ok()
    });
    if !text.contains(['\x1b', '\u{9b}']) {
        return text.into();
    }
    match ANSI.as_ref() {
        Some(ansi) => ansi.replace_all(text, "").into_owned(),
        None => text.into(),
    }
}

/// One active style: the code that starts it and the code that ends it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Code {
    pub start: String,
    pub end: String,
}

impl Code {
    fn new(start: String) -> Self {
        let end = end_code(&start);
        Self { start, end }
    }

    /// Bold and dim share an end code but can be active together.
    fn is_intensity(&self) -> bool {
        self.start == "\x1b[1m" || self.start == "\x1b[2m"
    }

    fn is_end(&self) -> bool {
        self.start
            .strip_prefix("\x1b[")
            .and_then(|rest| rest.strip_suffix('m'))
            .and_then(|code| code.parse().ok())
            .is_some_and(|code: u32| is_closing(code) && sgr(code) == self.start)
    }
}

fn end_code(start: &str) -> String {
    if start.starts_with(LINK_PREFIX) {
        return LINK_END.into();
    }
    let body = start.get(2..).unwrap_or_default();
    let end = match leading_number(body) {
        Some(code) if is_closing(code) => code,
        _ if body.starts_with("38") => 39,
        _ if body.starts_with("48") => 49,
        code => code.and_then(closing).unwrap_or(0),
    };
    sgr(end)
}

/// Split `1;3;31` but keep `38;5;n` and `38;2;r;g;b` whole.
fn split_compound(body: &str) -> Vec<String> {
    let parts: Vec<&str> = body.split(';').collect();
    let mut codes = Vec::new();
    let mut index = 0;
    while index < parts.len() {
        let extended = matches!(parts[index], "38" | "48");
        let size = match parts.get(index + 1) {
            Some(&"5") if extended && index + 2 < parts.len() => 3,
            Some(&"2") if extended && index + 4 < parts.len() => 5,
            _ => 1,
        };
        codes.push(format!("\x1b[{}m", parts[index..index + size].join(";")));
        index += size;
    }
    codes
}

/// The style codes at the start of `text` and their length.
fn style_codes(text: &str) -> Option<(Vec<Code>, usize)> {
    if let Some(link) = text.strip_prefix(LINK_PREFIX) {
        let url = LINK_PREFIX.len() + link.find(';')? + 1;
        let end = url + text[url..].find('\x07')? + 1;
        return Some((vec![Code::new(text[..end].into())], end));
    }
    let body = text.strip_prefix("\x1b[")?;
    let end = body.find(|ch: char| !ch.is_ascii_digit() && ch != ';')?;
    if body.as_bytes()[end] != b'm' {
        return None;
    }
    let codes = split_compound(&body[..end]);
    Some((codes.into_iter().map(Code::new).collect(), end + 3))
}

fn apply(active: &mut Vec<Code>, code: Code) {
    if code.start == RESET {
        active.clear();
    } else if code.is_end() {
        active.retain(|kept| kept.end != code.start);
    } else if code.is_intensity() {
        if !active.contains(&code) {
            active.push(code);
        }
    } else {
        active.retain(|kept| kept.end != code.end);
        active.push(code);
    }
}

/// One grapheme and the styles active on it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Glyph {
    pub text: String,
    pub styles: Vec<Code>,
}

/// Graphemes with their styles.
pub fn glyphs(text: &str) -> Vec<Glyph> {
    let mut active = Vec::new();
    let mut glyphs = Vec::new();
    let mut skip = 0;
    for (index, grapheme) in text.grapheme_indices(true) {
        if index < skip {
            continue;
        }
        if grapheme.starts_with('\x1b')
            && let Some((codes, length)) = style_codes(&text[index..])
        {
            skip = index + length;
            codes.into_iter().for_each(|code| apply(&mut active, code));
            continue;
        }
        glyphs.push(Glyph {
            text: grapheme.into(),
            styles: active.clone(),
        });
    }
    glyphs
}

fn push_unique(codes: &[&str], output: &mut String) {
    for (index, code) in codes.iter().enumerate() {
        if !codes[..index].contains(code) {
            output.push_str(code);
        }
    }
}

/// Append the fewest codes that change the active styles from `from` to `to`.
fn transition(from: &[Code], to: &[Code], output: &mut String) {
    let removed = |code: &&Code| {
        if code.is_intensity() {
            !to.iter().any(|kept| kept.start == code.start)
        } else {
            !to.iter().any(|kept| kept.end == code.end)
        }
    };
    let ended = from
        .iter()
        .filter(removed)
        .map(|code| code.end.as_str())
        .collect::<Vec<_>>();
    let started = to
        .iter()
        .filter(|code| !from.iter().any(|kept| kept.start == code.start))
        .map(|code| code.start.as_str());
    let codes: Vec<&str> = ended.into_iter().rev().chain(started).collect();
    push_unique(&codes, output);
}

/// Join styled cells back into one string with minimal codes.
pub fn join<'a>(glyphs: impl Iterator<Item = (&'a str, &'a [Code])>) -> String {
    let mut output = String::new();
    let mut active: Option<&[Code]> = None;
    for (text, styles) in glyphs {
        match active {
            None => {
                let codes: Vec<&str> = styles.iter().map(|code| code.start.as_str()).collect();
                push_unique(&codes, &mut output);
            }
            Some(before) => transition(before, styles, &mut output),
        }
        output.push_str(text);
        active = Some(styles);
    }
    transition(active.unwrap_or_default(), &[], &mut output);
    output
}
