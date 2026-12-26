//! Hard wrapping without trimming (wrap-ansi) and truncation at the end
//! (cli-truncate). Widths are fractional while the layout is still being solved.

use super::ansi::{self, RESET};
use super::width::{slice_width, width, wrap_width};
use unicode_segmentation::UnicodeSegmentation;

const ESCAPES: [char; 2] = ['\x1b', '\u{9b}'];

/// Rows never empty: the first row exists from the start.
struct Rows {
    done: Vec<String>,
    last: String,
}

impl Rows {
    fn start(&mut self, row: String) {
        self.done.push(std::mem::replace(&mut self.last, row));
    }
}

/// Split a word that is wider than the line. Characters inside escape sequences
/// are checked against the limit too, as in the original.
fn wrap_word(rows: &mut Rows, word: &str, columns: f64) {
    let characters: Vec<char> = word.chars().collect();
    let mut inside: Option<bool> = None;
    let mut visible = wrap_width(&rows.last) as f64;
    for (index, &ch) in characters.iter().enumerate() {
        let size = wrap_width(ch.encode_utf8(&mut [0; 4])) as f64;
        if visible + size <= columns {
            rows.last.push(ch);
        } else {
            rows.start(ch.into());
            visible = 0.0;
        }
        if ESCAPES.contains(&ch) {
            let link: String = characters[index + 1..].iter().take(4).collect();
            inside = Some(link == "]8;;");
        }
        if let Some(link) = inside {
            if ch == if link { '\x07' } else { 'm' } {
                inside = None;
            }
            continue;
        }
        visible += size;
        if visible == columns && index + 1 < characters.len() {
            rows.start(String::new());
            visible = 0.0;
        }
    }
    // The last row may hold nothing but escape characters.
    if visible == 0.0
        && !rows.last.is_empty()
        && let Some(previous) = rows.done.pop()
    {
        rows.last = previous + &rows.last;
    }
}

fn split_rows(line: &str, columns: f64) -> String {
    let mut rows = Rows {
        done: Vec::new(),
        last: String::new(),
    };
    for (index, word) in line.split(' ').enumerate() {
        let length = wrap_width(word) as f64;
        let mut row = wrap_width(&rows.last) as f64;
        if index != 0 {
            if row >= columns {
                rows.start(String::new());
                row = 0.0;
            }
            rows.last.push(' ');
            row += 1.0;
        }
        if length > columns {
            let remaining = columns - row;
            let this_line = 1.0 + ((length - remaining - 1.0) / columns).floor();
            let next_line = ((length - 1.0) / columns).floor();
            if next_line < this_line {
                rows.start(String::new());
            }
            wrap_word(&mut rows, word, columns);
            continue;
        }
        if row + length > columns && row > 0.0 && length > 0.0 {
            rows.start(String::new());
        }
        rows.last.push_str(word);
    }
    rows.done.push(rows.last);
    rows.done.join("\n")
}

/// The style and link that a line break has to close and reopen.
#[derive(Default)]
struct Open<'a> {
    code: Option<u32>,
    link: Option<&'a str>,
}

impl<'a> Open<'a> {
    /// Find the next single SGR code or link, wherever it starts.
    fn read(&mut self, text: &'a str) {
        let found = text.char_indices().find_map(|(index, ch)| {
            let rest = &text[index..];
            if ch == '[' {
                return single_code(rest).map(Ok);
            }
            let body = rest.strip_prefix("]8;;")?;
            let line = body.split('\n').next().unwrap_or_default();
            line.rfind('\x07').map(|end| Err(&line[..end]))
        });
        match found {
            Some(Ok(code)) => self.code = (code != 39).then_some(code),
            Some(Err(link)) => self.link = (!link.is_empty()).then_some(link),
            None => {}
        }
    }

    fn end(&self) -> Option<(u32, u32)> {
        let code = self.code.filter(|code| *code != 0)?;
        Some((code, ansi::closing(code)?))
    }
}

/// `[31m`, but not a code with several parameters.
fn single_code(text: &str) -> Option<u32> {
    let body = &text[1..];
    let end = body.find(|ch: char| !ch.is_ascii_digit())?;
    (end > 0 && body.as_bytes()[end] == b'm')
        .then(|| body[..end].parse().ok())
        .flatten()
}

fn reopen_styles(text: &str) -> String {
    if !text.contains(ESCAPES) {
        return text.into();
    }
    let mut output = String::with_capacity(text.len());
    let mut open = Open::default();
    for (index, ch) in text.char_indices() {
        output.push(ch);
        if ESCAPES.contains(&ch) {
            open.read(&text[index..]);
        }
        let end = open.end();
        if text[index + ch.len_utf8()..].starts_with('\n') {
            if open.link.is_some() {
                output.push_str(ansi::LINK_END);
            }
            if let Some((_, close)) = end {
                output.push_str(&ansi::sgr(close));
            }
        } else if ch == '\n' {
            if let Some((code, _)) = end {
                output.push_str(&ansi::sgr(code));
            }
            if let Some(link) = open.link {
                output.push_str(&format!("\x1b]8;;{link}\x07"));
            }
        }
    }
    output
}

/// Wrap every line to `columns`.
pub fn wrap(text: &str, columns: f64) -> String {
    let normalizer = icu_normalizer::ComposingNormalizerBorrowed::new_nfc();
    let text = normalizer.normalize(text).replace("\r\n", "\n");
    let lines: Vec<String> = text
        .split('\n')
        .map(|line| reopen_styles(&split_rows(line, columns)))
        .collect();
    lines.join("\n")
}

/// One piece of a string that is being cut.
enum Piece<'a> {
    Style(&'a str),
    Link {
        code: &'a str,
        open: bool,
    },
    Control(&'a str),
    /// `None` continues the cluster before it.
    Text {
        text: &'a str,
        width: Option<usize>,
    },
}

/// The sequence at the start of `text`; sanitized text holds only SGR and OSC.
fn escape(text: &str) -> Option<Piece<'_>> {
    if let Some(body) = text.strip_prefix("\x1b[") {
        let end = body.find('m')? + 3;
        return Some(Piece::Style(&text[..end]));
    }
    let body = text.strip_prefix("\x1b]")?;
    let bell = body.find('\x07').map(|end| (end, end + 3));
    let terminator = body.find("\x1b\\").map(|end| (end, end + 4));
    let (content, end) = match (bell, terminator) {
        (Some(bell), Some(other)) => bell.min(other),
        (bell, other) => bell.or(other)?,
    };
    let code = &text[..end];
    let Some(link) = body[..content].strip_prefix("8;") else {
        return Some(Piece::Control(code));
    };
    let open = link.split_once(';').is_some_and(|(_, url)| !url.is_empty());
    Some(Piece::Link { code, open })
}

/// Styles may sit inside a grapheme cluster, so clusters are found in the text
/// without them. Later characters of a cluster have no width of their own.
fn pieces(text: &str) -> Vec<Piece<'_>> {
    let mut pieces = Vec::new();
    let mut visible = String::new();
    let mut rest = text;
    while let Some(first) = rest.chars().next() {
        let piece = (first == '\x1b').then(|| escape(rest)).flatten();
        let size = match &piece {
            Some(Piece::Style(code) | Piece::Control(code) | Piece::Link { code, .. }) => {
                code.len()
            }
            _ => first.len_utf8(),
        };
        pieces.push(piece.unwrap_or(Piece::Text {
            text: &rest[..size],
            width: None,
        }));
        if !matches!(
            pieces.last(),
            Some(Piece::Style(_) | Piece::Control(_) | Piece::Link { .. })
        ) {
            visible.push(first);
        }
        rest = &rest[size..];
    }
    let mut clusters = visible.grapheme_indices(true).peekable();
    let mut offset = 0;
    for piece in &mut pieces {
        if let Piece::Text { text, width } = piece {
            *width = clusters
                .next_if(|(start, _)| *start == offset)
                .map(|(_, cluster)| slice_width(cluster));
            offset += text.len();
        }
    }
    pieces
}

/// Active styles by end code, in the order they were started.
#[derive(Default)]
struct Active(Vec<(u32, String)>);

impl Active {
    /// Apply a sequence. Returns whether it only ended something active.
    fn apply(&mut self, code: &str, dry_run: bool) -> bool {
        let body = &code[2..code.len() - 1];
        let parts: Vec<&str> = body.split(';').collect();
        let (mut starts, mut ends) = (false, false);
        let mut index = 0;
        while index < parts.len() {
            let number = if body.is_empty() {
                Some(0)
            } else {
                ansi::leading_number(parts[index])
            };
            let size = match (number, parts.get(index + 1)) {
                (Some(38 | 48), Some(&"5")) if index + 2 < parts.len() => 3,
                (Some(38 | 48), Some(&"2")) if index + 4 < parts.len() => 5,
                _ => 1,
            };
            let part = parts[index..index + size].join(";");
            index += size;
            match number {
                None => {}
                Some(0) => {
                    ends |= !self.0.is_empty();
                    if !dry_run {
                        self.0.clear();
                    }
                }
                Some(code) if ansi::is_closing(code) => {
                    ends |= self.0.iter().any(|(end, _)| *end == code);
                    if !dry_run {
                        self.0.retain(|(end, _)| *end != code);
                    }
                }
                Some(code) => {
                    starts = true;
                    let end = match code {
                        38 => 39,
                        48 => 49,
                        code => ansi::closing(code).unwrap_or(0),
                    };
                    if !dry_run {
                        self.0.retain(|(kept, _)| *kept != end);
                        self.0.push((end, format!("\x1b[{part}m")));
                    }
                }
            }
        }
        ends && !starts
    }

    fn undo(&self) -> String {
        let ends: Vec<String> = self
            .0
            .iter()
            .rev()
            .map(|(end, _)| ansi::sgr(*end))
            .collect();
        ends.concat()
    }
}

/// Whether the pieces start with styles in the middle of a cluster.
fn splits_cluster(pieces: &[Piece<'_>]) -> bool {
    let is_style = |piece: &&Piece<'_>| !matches!(piece, Piece::Text { .. });
    let styles = pieces.iter().take_while(is_style).count();
    styles > 0 && matches!(pieces.get(styles), Some(Piece::Text { width: None, .. }))
}

/// `sliceAnsi(text, 0, end)`.
fn slice(text: &str, end: f64) -> String {
    let mut active = Active::default();
    let mut link: Option<&str> = None;
    let mut position = 0.0;
    let mut output = String::new();
    let mut started = false;
    let pieces = pieces(text);
    for (index, piece) in pieces.iter().enumerate() {
        let past = position >= end && !splits_cluster(&pieces[index..]);
        match *piece {
            Piece::Text { width: Some(_), .. } if past => break,
            Piece::Text { text, width } => {
                if !started {
                    started = true;
                    output = active.0.iter().map(|(_, code)| code.as_str()).collect();
                    output.push_str(link.unwrap_or_default());
                }
                output.push_str(text);
                position += width.unwrap_or(0) as f64;
                continue;
            }
            Piece::Style(code) => {
                if past && !active.apply(code, true) {
                    continue;
                }
                active.apply(code, false);
                output.push_str(if started { code } else { "" });
            }
            Piece::Link { code, open } => {
                if past && (open || link.is_none()) {
                    continue;
                }
                link = open.then_some(code);
                output.push_str(if started { code } else { "" });
            }
            Piece::Control(code) => output.push_str(if started && !past { code } else { "" }),
        }
    }
    if !started {
        return String::new();
    }
    if let Some(code) = link {
        output.push_str("\x1b]8;;");
        output.push_str(if code.ends_with('\x07') {
            "\x07"
        } else {
            "\x1b\\"
        });
    }
    output + &active.undo()
}

/// Where the closing codes at the end of `text` start.
fn trailing_codes(text: &str) -> usize {
    let mut start = text.len();
    while let Some(body) = text[..start].strip_suffix('m') {
        let codes = body.trim_end_matches(|ch: char| ch.is_ascii_digit() || ch == ';');
        match codes.strip_suffix("\x1b[") {
            Some(before) => start = before.len(),
            None => break,
        }
    }
    start
}

/// Cut `text` to `columns`, ending with an ellipsis in the style of the cut.
pub fn truncate(text: &str, columns: f64) -> String {
    if columns < 1.0 {
        return String::new();
    }
    if width(text) as f64 <= columns {
        return text.into();
    }
    if columns == 1.0 {
        return "…".into();
    }
    let kept = slice(text, columns - 1.0);
    let (visible, codes) = kept.split_at(trailing_codes(&kept));
    format!("{visible}…{codes}")
}

#[allow(dead_code)]
const _: &str = RESET;
