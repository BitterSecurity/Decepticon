//! Select Graphic Rendition sequences: reading, tracking and writing them.

use super::color::Color;

pub const RESET: &str = "\x1b[m";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Param {
    pub value: Option<u32>,
    /// A colon follows, so the next value is a sub-parameter of this one.
    pub more: bool,
}

impl Param {
    pub fn or_zero(self) -> u32 {
        self.value.unwrap_or(0)
    }
}

/// Reads the sequence `ESC [ … m` at the start of `bytes` and returns its
/// parameters and length. Other sequences give `None`.
pub fn read_sgr(bytes: &[u8]) -> Option<(Vec<Param>, usize)> {
    let body = bytes.strip_prefix(b"\x1b[")?;
    let end = body
        .iter()
        .position(|b| !matches!(b, b'0'..=b'9' | b';' | b':'))?;
    (body[end] == b'm').then(|| (parse_params(&body[..end]), end + 3))
}

fn parse_params(body: &[u8]) -> Vec<Param> {
    if body.is_empty() {
        return Vec::new();
    }
    let mut params = Vec::new();
    let mut value: Option<u32> = None;
    for &byte in body {
        if byte.is_ascii_digit() {
            let digit = u32::from(byte - b'0');
            value = Some(value.unwrap_or(0).saturating_mul(10).saturating_add(digit));
        } else {
            let more = byte == b':';
            params.push(Param { value, more });
            value = None;
        }
    }
    params.push(Param { value, more: false });
    params
}

/// Reads the colour that starts at a 38, 48 or 58 parameter. Returns how many
/// parameters it took, or `None` when they do not describe a colour.
pub fn read_color(params: &[Param]) -> Option<(Option<Color>, usize)> {
    let kind = params.get(1)?.or_zero();
    match kind {
        0 => Some((None, 2)),
        1 => Some((Some(Color::Rgb(0, 0, 0)), 2)),
        2 => {
            let (values, used) = color_values(params, 5)?;
            Some((Some(Color::Rgb(values[0], values[1], values[2])), used))
        }
        3 => {
            let (values, used) = color_values(params, 5)?;
            let color = Color::from_cmyk(values[0], values[1], values[2], 0);
            Some((Some(color), used))
        }
        4 | 6 => {
            let (values, used) = color_values(params, 6)?;
            let last = *values.get(3)?;
            let color = match kind {
                4 => Color::from_cmyk(values[0], values[1], values[2], last),
                _ => Color::Rgb(values[0], values[1], values[2]),
            };
            Some((Some(color), used))
        }
        5 => {
            let index = params.get(2)?;
            let consistent = params[0].more == params[1].more && !index.more;
            consistent.then(|| (Some(Color::Indexed(index.or_zero() as u8)), 3))
        }
        _ => None,
    }
}

/// The three or four components of a direct colour, whose place depends on how
/// many of the optional sub-parameters are there.
fn color_values(params: &[Param], minimum: usize) -> Option<(Vec<u8>, usize)> {
    let count = params.len();
    if count < minimum {
        return None;
    }
    let chain = params.iter().take_while(|p| p.more).count();
    let is_rgb = params[1].or_zero() == 2;
    let plain = params[..5].iter().all(|p| !p.more);
    let (range, used) = match chain {
        8.. if count > 8 => (3..7, 9),
        7.. if count > 7 => (3..7, 8),
        6.. if count > 6 => (3..7, 7),
        5 if count > 5 => (3..6, 6),
        4 if is_rgb => (2..5, 5),
        0 if is_rgb && plain => (2..5, 5),
        _ => return None,
    };
    let values = params[range].iter().map(|p| p.or_zero() as u8).collect();
    Some((values, used))
}

/// SGR codes of the on/off attributes, in the order they are written.
const ATTRIBUTES: [u32; 8] = [1, 2, 3, 5, 6, 7, 8, 9];

/// The text style in force after the sequences read so far.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Pen {
    attributes: [bool; 8],
    underline: u32,
    foreground: Option<Color>,
    background: Option<Color>,
    underline_color: Option<Color>,
}

impl Pen {
    pub fn is_plain(&self) -> bool {
        *self == Pen::default()
    }

    pub fn apply(&mut self, params: &[Param]) {
        if params.is_empty() {
            *self = Pen::default();
        }
        let mut index = 0;
        while index < params.len() {
            index += self.apply_one(&params[index..]);
        }
    }

    /// Applies the first parameter and returns how many it used.
    fn apply_one(&mut self, params: &[Param]) -> usize {
        let code = params[0].or_zero();
        match code {
            0 => *self = Pen::default(),
            4 => return self.apply_underline(params),
            1..=9 => self.set(&[code], true),
            22 => self.set(&[1, 2], false),
            25 => self.set(&[5, 6], false),
            24 => self.underline = 0,
            23 | 27..=29 => self.set(&[code - 20], false),
            _ => return self.apply_color(code, params),
        }
        1
    }

    fn set(&mut self, codes: &[u32], on: bool) {
        for (flag, code) in self.attributes.iter_mut().zip(ATTRIBUTES) {
            if codes.contains(&code) {
                *flag = on;
            }
        }
    }

    fn apply_underline(&mut self, params: &[Param]) -> usize {
        match params.get(1) {
            Some(next) if params[0].more => {
                if next.or_zero() <= 5 {
                    self.underline = next.or_zero();
                    return 2;
                }
            }
            _ => self.underline = 1,
        }
        1
    }

    fn apply_color(&mut self, code: u32, params: &[Param]) -> usize {
        let (color, used) = match code {
            38 | 48 | 58 => match read_color(params) {
                Some(found) => found,
                None => return 1,
            },
            30..=37 | 40..=47 => (basic(code % 10), 1),
            90..=97 | 100..=107 => (basic(code % 10 + 8), 1),
            _ => (None, 1),
        };
        match code {
            30..=39 | 90..=97 => self.foreground = color,
            40..=49 | 100..=107 => self.background = color,
            58 | 59 => self.underline_color = color,
            _ => {}
        }
        used
    }

    /// The sequence that turns this style on.
    pub fn sequence(&self) -> String {
        let mut codes: Vec<String> = self
            .attributes
            .iter()
            .zip(ATTRIBUTES)
            .filter(|(on, _)| **on)
            .map(|(_, code)| code.to_string())
            .collect();
        match self.underline {
            0 => {}
            1 => codes.push("4".to_string()),
            style => codes.push(format!("4:{style}")),
        }
        codes.extend(self.foreground.map(Color::foreground_code));
        codes.extend(self.background.map(Color::background_code));
        codes.extend(self.underline_color.map(Color::underline_code));
        sequence(&codes)
    }
}

fn basic(index: u32) -> Option<Color> {
    Some(Color::Basic(index as u8))
}

pub fn sequence(codes: &[String]) -> String {
    format!("\x1b[{}m", codes.join(";"))
}

/// Closes the style before every newline and opens it again after it, so that
/// each line stands on its own. A style still open at the end stays open.
pub fn reopen_on_newlines(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut pen = Pen::default();
    for piece in text.split_inclusive('\n') {
        let line = piece.strip_suffix('\n').unwrap_or(piece);
        track(line, &mut pen);
        out.push_str(line);
        if line.len() == piece.len() {
            continue;
        }
        if pen.is_plain() {
            out.push('\n');
        } else {
            out.push_str(RESET);
            out.push('\n');
            out.push_str(&pen.sequence());
        }
    }
    out
}

fn track(line: &str, pen: &mut Pen) {
    let bytes = line.as_bytes();
    let mut index = 0;
    while let Some(offset) = bytes[index..].iter().position(|&b| b == 0x1b) {
        index += offset;
        match read_sgr(&bytes[index..]) {
            Some((params, length)) => {
                pen.apply(&params);
                index += length;
            }
            None => index += 1,
        }
    }
}
