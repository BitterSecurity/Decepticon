//! Lists and their items.

use std::sync::LazyLock;

use regex::Regex;

use super::lexer::{Item, Kind, Lexer, List, Token, after};
use super::patterns::{RULES, Result, group};
use crate::js;

/// Lines that end a list item, for items indented by up to three columns.
struct Breaks {
    bullet: Option<Regex>,
    rule: Option<Regex>,
    block: Option<Regex>,
}

static BREAKS: LazyLock<Vec<Breaks>> = LazyLock::new(|| {
    let build = |indent: usize| {
        let regex = |body: &str| Regex::new(&format!("^ {{0,{indent}}}{body}")).ok();
        Breaks {
            bullet: regex(r"(?:[*+-]|[0-9]{1,9}[.)])(?:[ \t]|$)"),
            rule: regex(r"(?:(?:- *){3,}|(?:_ *){3,}|(?:\* *){3,})$"),
            block: regex(r"(?:```|~~~|#|<(?:(?i:[a-z])[^\n\r\x{2028}\x{2029}]*>|!--))"),
        }
    };
    (0..=3).map(build).collect()
});

fn matches(pattern: Option<&Regex>, line: &str) -> bool {
    pattern.is_some_and(|pattern| pattern.is_match(line))
}

/// `text.search(/[^ ]/)`.
fn first_non_space(text: &str) -> Option<usize> {
    text.find(|ch| ch != ' ')
}

fn first_line(text: &str) -> &str {
    text.split('\n').next().unwrap_or_default()
}

fn is_blank(text: &str) -> bool {
    js::trim(text).is_empty()
}

/// Two line breaks with only blanks between and after them.
fn ends_with_blank_lines(raw: &str) -> bool {
    let trimmed = raw.trim_end_matches([' ', '\t', '\n']);
    raw[trimmed.len()..].matches('\n').count() >= 2
}

/// The kind of marker that all items of a list share.
struct Marker {
    ordered: bool,
    end: char,
}

impl Marker {
    /// The item's marker with its indentation, and the rest of its first line.
    fn item<'a>(&self, source: &'a str) -> Option<(&'a str, &'a str)> {
        let line = source.split_inclusive('\n').next()?;
        let spaces = line.bytes().take_while(|byte| *byte == b' ').count();
        let body = &line[spaces.min(line.len())..];
        let digits = body.bytes().take_while(u8::is_ascii_digit).count();
        let expected = if self.ordered {
            (1..=9).contains(&digits)
        } else {
            digits == 0
        };
        if spaces > 3 || !expected || !body[digits..].starts_with(self.end) {
            return None;
        }
        let (marker, content) = line.split_at(spaces + digits + 1);
        (content.is_empty() || content.starts_with([' ', '\t', '\n'])).then_some((marker, content))
    }
}

/// An item while its lines are collected.
struct Draft<'a> {
    raw: String,
    contents: String,
    rest: &'a str,
    /// The latest line without the item's indentation.
    line: String,
    indent: usize,
    blank: bool,
}

impl<'a> Draft<'a> {
    fn new(marker: &str, content: &str, rest: &'a str) -> Self {
        let first = first_line(content);
        let tabs = first.bytes().take_while(|byte| *byte == b'\t').count();
        let line = "   ".repeat(tabs) + &first[tabs..];
        let blank = is_blank(&line);
        let mut contents = String::new();
        let indent = if blank {
            marker.len() + 1
        } else {
            let indent = first_non_space(content).unwrap_or(0);
            let indent = if indent > 4 { 1 } else { indent };
            contents = js::slice_from(&line, indent);
            indent + marker.len()
        };
        Self {
            raw: format!("{marker}{content}"),
            contents,
            rest,
            line,
            indent,
            blank,
        }
    }

    /// Take a source line into the item.
    fn take(&mut self, raw: &str) {
        self.raw.push_str(raw);
        self.raw.push('\n');
        self.rest = after(self.rest, raw.len() + 1);
    }

    /// Whether the previous line cannot be continued without indentation.
    fn is_closed(&self, breaks: &Breaks) -> bool {
        let line = self.line.replace('\t', "    ");
        self.blank
            || first_non_space(&line).is_some_and(|column| column >= 4)
            || (matches(breaks.block.as_ref(), &self.line) && !is_html(&self.line))
            || matches(breaks.rule.as_ref(), &self.line)
    }

    fn collect(&mut self) {
        let Some(breaks) = BREAKS.get((self.indent - 1).min(3)) else {
            return;
        };
        while !self.rest.is_empty() {
            let raw = first_line(self.rest);
            let ends = [&breaks.block, &breaks.bullet, &breaks.rule];
            if ends.iter().any(|pattern| matches(pattern.as_ref(), raw)) {
                break;
            }
            let line = raw.replace('\t', "    ");
            let blank = is_blank(raw);
            let inside = first_non_space(&line).is_some_and(|column| column >= self.indent);
            let content = js::slice_from(&line, self.indent);
            if inside || blank {
                self.contents = format!("{}\n{content}", self.contents);
            } else {
                if self.is_closed(breaks) {
                    break;
                }
                self.contents = format!("{}\n{raw}", self.contents);
            }
            self.blank |= blank;
            self.take(raw);
            self.line = content;
        }
    }
}

/// The original does not check the previous line for HTML.
fn is_html(line: &str) -> bool {
    line.trim_start_matches(' ').starts_with('<')
}

/// Split `[x] text` into its state and text.
fn task(contents: &str) -> (Option<bool>, &str) {
    let mut chars = contents.chars();
    let mark = (chars.next(), chars.next(), chars.next(), chars.next());
    let (Some('['), Some(state @ (' ' | 'x' | 'X')), Some(']'), Some(' ')) = mark else {
        return (None, contents);
    };
    (Some(state != ' '), contents[3..].trim_start_matches(' '))
}

impl Lexer {
    pub(super) fn list(&mut self, source: &str) -> Result<Option<Token>> {
        let Some(found) = RULES.list.captures(source)? else {
            return Ok(None);
        };
        let bullet = js::trim(group(&found, 1));
        let marker = Marker {
            ordered: bullet.len() > 1,
            end: bullet.chars().last().unwrap_or('*'),
        };
        let mut raws: Vec<String> = Vec::new();
        let mut list = List {
            ordered: marker.ordered,
            ..List::default()
        };
        let mut rest = source;
        let mut ends_blank = false;
        while let Some((start, content)) = marker.item(rest) {
            if RULES.hr.is_match(rest)? {
                break;
            }
            let mut draft = Draft::new(start, content, &rest[start.len() + content.len()..]);
            let next = first_line(draft.rest);
            if draft.blank && next.trim_matches([' ', '\t']).is_empty() {
                draft.take(next);
            } else {
                draft.collect();
            }
            list.loose |= ends_blank;
            ends_blank |= !list.loose && ends_with_blank_lines(&draft.raw);
            let (checked, text) = task(&draft.contents);
            list.items.push(Item {
                checked,
                text: text.into(),
                tokens: Vec::new(),
            });
            raws.push(draft.raw);
            rest = draft.rest;
        }
        let Some(last) = list.items.last_mut() else {
            return Ok(None);
        };
        last.text.truncate(js::trim_end(&last.text).len());
        self.items(&mut list)?;
        Ok(Some(Token {
            raw: js::trim_end(&raws.concat()).into(),
            text: String::new(),
            kind: Kind::List(list),
        }))
    }

    /// Read the items' blocks. Blank lines between them spread out the list.
    fn items(&mut self, list: &mut List) -> Result<()> {
        for item in &mut list.items {
            self.top = false;
            item.tokens = self.blocks(&item.text)?;
            list.loose |= item.tokens.iter().any(|token| {
                matches!(token.kind, Kind::Space) && token.raw.matches('\n').count() >= 2
            });
        }
        Ok(())
    }
}
