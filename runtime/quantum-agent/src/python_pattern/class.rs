//! Character classes and the escapes that stand for one character.

use super::width::Width;
use super::{DOTTED_I, Reader, SPACE, WORD};

/// `\d`, `\s`, `\w` and their opposites, which stand alone and inside a class.
pub(super) fn category(ch: char) -> Option<String> {
    Some(match ch {
        'd' | 'D' => format!("\\{ch}"),
        's' => format!("[{SPACE}]"),
        'S' => format!("[^{SPACE}]"),
        'w' => format!("[{WORD}]"),
        'W' => format!("[^{WORD}]"),
        _ => return None,
    })
}

/// What Python takes for the same letter when it ignores case.
const I_FORMS: [char; 4] = ['i', 'I', '\u{130}', '\u{131}'];

pub(super) fn folds_to_i(ch: char) -> bool {
    I_FORMS.contains(&ch)
}

enum Item {
    Char(char),
    Category(String),
}

fn escaped(ch: char) -> String {
    format!("\\x{{{:x}}}", u32::from(ch))
}

impl Reader {
    /// The character of an escape such as `\n`, `\x41` or `\-`.
    pub(super) fn escaped_char(&mut self, start: usize, ch: char) -> Result<char, String> {
        Ok(match ch {
            'a' => '\u{7}',
            'f' => '\u{c}',
            'n' => '\n',
            'r' => '\r',
            't' => '\t',
            'v' => '\u{b}',
            'x' => self.hexadecimal(start, 2)?,
            'u' => self.hexadecimal(start, 4)?,
            'U' => self.hexadecimal(start, 8)?,
            '0' => self.octal(start, 3)?,
            'N' => {
                return Err(self.error("named character escapes are not supported", start));
            }
            _ if ch.is_ascii_alphanumeric() => {
                return Err(self.error(format!("bad escape \\{ch}"), start));
            }
            _ => ch,
        })
    }

    fn hexadecimal(&mut self, start: usize, digits: usize) -> Result<char, String> {
        let from = self.at;
        while self.at < from + digits && self.peek().is_some_and(|ch| ch.is_ascii_hexdigit()) {
            self.at += 1;
        }
        let shown = self.slice(start, self.at);
        if self.at < from + digits {
            return Err(self.error(format!("incomplete escape {shown}"), start));
        }
        let number = u32::from_str_radix(&self.slice(from, self.at), 16).unwrap_or(u32::MAX);
        char::from_u32(number).ok_or_else(|| self.error(format!("bad escape {shown}"), start))
    }

    /// Up to `most` octal digits after the backslash at `start`.
    pub(super) fn octal(&mut self, start: usize, most: usize) -> Result<char, String> {
        self.at = start + 1;
        while self.at < start + 1 + most && self.peek().is_some_and(|ch| ch.is_digit(8)) {
            self.at += 1;
        }
        let number = u32::from_str_radix(&self.slice(start + 1, self.at), 8).unwrap_or(u32::MAX);
        if number > 0o377 {
            let shown = self.slice(start, self.at);
            let message = format!("octal escape value {shown} outside of range 0-0o377");
            return Err(self.error(message, start));
        }
        char::from_u32(number).ok_or_else(|| self.error("bad escape", start))
    }

    fn class_item(&mut self, class: usize) -> Result<Item, String> {
        let start = self.at;
        let unterminated = "unterminated character set";
        let Some(ch) = self.next() else {
            return Err(self.error(unterminated, class));
        };
        if ch != '\\' {
            return Ok(Item::Char(ch));
        }
        let Some(ch) = self.next() else {
            return Err(self.error("bad escape (end of pattern)", start));
        };
        if let Some(category) = category(ch) {
            return Ok(Item::Category(category));
        }
        Ok(Item::Char(match ch {
            'b' => '\u{8}',
            '0'..='7' => self.octal(start, 3)?,
            _ => self.escaped_char(start, ch)?,
        }))
    }

    /// One member of a class: a character, a range or a category.
    fn class_member(&mut self, class: usize, folds_i: &mut bool) -> Result<String, String> {
        let start = self.at;
        let low = self.class_item(class)?;
        let ranged = self.peek() == Some('-') && self.pattern.get(self.at + 1) != Some(&']');
        if !ranged {
            return Ok(match low {
                Item::Char(ch) => {
                    *folds_i |= folds_to_i(ch);
                    escaped(ch)
                }
                Item::Category(category) => category,
            });
        }
        self.at += 1;
        let high = self.class_item(class)?;
        match (low, high) {
            (Item::Char(low), Item::Char(high)) if low <= high => {
                *folds_i |= I_FORMS.iter().any(|ch| (low..=high).contains(ch));
                Ok(format!("{}-{}", escaped(low), escaped(high)))
            }
            _ => {
                let shown = self.slice(start, self.at);
                Err(self.error(format!("bad character range {shown}"), start))
            }
        }
    }

    /// The class whose `[` is at `start`.
    pub(super) fn class(&mut self, start: usize) -> Result<(), String> {
        let mut text = String::from("[");
        if self.eat('^') {
            text.push('^');
        }
        let (first, mut folds_i) = (self.at, false);
        while self.at == first || self.peek() != Some(']') {
            text.push_str(&self.class_member(start, &mut folds_i)?);
        }
        self.at += 1;
        if folds_i && !self.flags.exact_case {
            text.push('i');
            text.push_str(DOTTED_I);
        }
        text.push(']');
        self.out.push_str(&text);
        self.item(Width::ONE);
        Ok(())
    }
}
