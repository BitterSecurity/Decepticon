//! Splits Markdown into blocks, following marked's lexer step by step.

use std::collections::HashMap;
use std::rc::Rc;

use super::inline::Inline;
use super::patterns::{Failure, RULES, Result, group};
use crate::js;

/// Containers nested deeper than this are shown unformatted.
const MAX_DEPTH: usize = 100;

#[derive(Debug)]
pub struct Token {
    pub raw: String,
    pub text: String,
    pub kind: Kind,
}

/// Inline content is an index into [`Document::inline`].
#[derive(Debug)]
pub enum Kind {
    Space,
    Code,
    Heading {
        inline: usize,
    },
    Rule,
    Quote(Vec<Token>),
    List(List),
    Html,
    Table {
        header: Vec<usize>,
        rows: Vec<Vec<usize>>,
    },
    Paragraph(usize),
    Text,
}

#[derive(Debug, Default)]
pub struct List {
    pub ordered: bool,
    pub loose: bool,
    pub items: Vec<Item>,
}

#[derive(Debug)]
pub struct Item {
    pub checked: Option<bool>,
    pub text: String,
    pub tokens: Vec<Token>,
}

pub struct Document {
    pub tokens: Vec<Token>,
    pub inline: Vec<Vec<Inline>>,
}

pub struct Target {
    pub href: String,
    pub title: String,
}

#[derive(Default)]
pub struct Lexer {
    pub(super) links: HashMap<String, Rc<Target>>,
    /// Inline sources in the order they are parsed after all blocks.
    queue: Vec<String>,
    /// Whether paragraphs are recognized; list items start with plain text.
    pub(super) top: bool,
    pub(super) in_link: bool,
    depth: usize,
}

pub fn lex(source: &str) -> Result<Document> {
    let source = source.replace("\r\n", "\n").replace('\r', "\n");
    let mut lexer = Lexer {
        top: true,
        ..Lexer::default()
    };
    let tokens = lexer.blocks(&source)?;
    let queue = std::mem::take(&mut lexer.queue);
    let inline: Result<Vec<_>> = queue.iter().map(|source| lexer.inline(source)).collect();
    Ok(Document {
        tokens,
        inline: inline?,
    })
}

fn token(raw: &str, text: impl Into<String>, kind: Kind) -> Token {
    Token {
        raw: raw.into(),
        text: text.into(),
        kind,
    }
}

/// `text.substring(length)`, which may be past the end.
pub(super) fn after(text: &str, length: usize) -> &str {
    text.get(length..).unwrap_or_default()
}

/// Add a block and return how much of the source it used.
fn push(next: Token, tokens: &mut Vec<Token>) -> usize {
    let length = next.raw.len();
    tokens.push(next);
    length
}

/// Remove escaping backslashes before punctuation.
pub(super) fn unescape(text: &str) -> Result<String> {
    let mut output = String::new();
    let mut start = 0;
    while let Some(found) = RULES.any_punctuation.captures_at(text, start)? {
        let Some(whole) = found.get(0) else { break };
        output.push_str(&text[start..whole.start()]);
        output.push_str(group(&found, 1));
        start = whole.end();
    }
    Ok(output + &text[start..])
}

/// Remove one level of indentation. Spaces before a tab are removed alone.
fn unindent_code(line: &str) -> &str {
    let spaces = line.bytes().take_while(|byte| *byte == b' ').count();
    match spaces {
        0 => line.strip_prefix('\t').unwrap_or(line),
        _ => &line[spaces.min(4)..],
    }
}

fn code(source: &str) -> Result<Option<Token>> {
    let Some(raw) = RULES.code.matched(source)? else {
        return Ok(None);
    };
    let lines = raw.split_inclusive(['\n', '\u{2028}', '\u{2029}']);
    let text: String = lines.map(unindent_code).collect();
    Ok(Some(token(raw, text.trim_end_matches('\n'), Kind::Code)))
}

fn leading_space(line: &str) -> usize {
    js::len(line) - js::len(js::trim_start(line))
}

/// Code in an indented fence loses the fence's own indentation.
fn compensate_indent(raw: &str, text: &str) -> String {
    let indent = leading_space(raw);
    if indent == 0 || !raw[indent..].starts_with("```") {
        return text.into();
    }
    let lines: Vec<String> = text
        .split('\n')
        .map(|line| {
            if leading_space(line) >= indent {
                js::slice_from(line, indent)
            } else {
                line.into()
            }
        })
        .collect();
    lines.join("\n")
}

fn fences(source: &str) -> Result<Option<Token>> {
    let Some(found) = RULES.fences.captures(source)? else {
        return Ok(None);
    };
    let raw = group(&found, 0);
    let text = compensate_indent(raw, group(&found, 3));
    Ok(Some(token(raw, text, Kind::Code)))
}

/// Cut a table row into trimmed cells; `\|` is a literal pipe.
fn split_cells(row: &str, count: Option<usize>) -> Vec<String> {
    let mut cells = vec![String::new()];
    let mut escaped = false;
    for ch in row.chars() {
        if ch == '|' && !escaped {
            cells.push(String::new());
        } else if let Some(cell) = cells.last_mut() {
            cell.push(ch);
        }
        escaped = ch == '\\' && !escaped;
    }
    if js::trim(&cells[0]).is_empty() {
        cells.remove(0);
    }
    if cells.last().is_some_and(|cell| js::trim(cell).is_empty()) {
        cells.pop();
    }
    if let Some(count) = count {
        cells.resize(count, String::new());
    }
    cells
        .iter()
        .map(|cell| js::trim(cell).replace("\\|", "|"))
        .collect()
}

impl Lexer {
    /// Queue text for inline parsing.
    fn queue(&mut self, source: impl Into<String>) -> usize {
        self.queue.push(source.into());
        self.queue.len() - 1
    }

    pub(super) fn blocks(&mut self, source: &str) -> Result<Vec<Token>> {
        let mut tokens = Vec::new();
        self.blocks_into(source, &mut tokens, false)?;
        Ok(tokens)
    }

    /// `clipped` joins a first paragraph to the one before it.
    pub(super) fn blocks_into(
        &mut self,
        source: &str,
        tokens: &mut Vec<Token>,
        mut clipped: bool,
    ) -> Result<()> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(Failure::Depth);
        }
        let mut rest = source;
        while !rest.is_empty() {
            let length = if let Some(length) = self.space_or_code(rest, tokens)? {
                length
            } else if let Some(next) = self.next_block(rest)? {
                push(next, tokens)
            } else {
                self.definition_or_text(rest, tokens, &mut clipped)?
            };
            if length == 0 {
                return Err(Failure::Stuck);
            }
            rest = after(rest, length);
        }
        self.top = true;
        self.depth -= 1;
        Ok(())
    }

    fn space_or_code(&mut self, source: &str, tokens: &mut Vec<Token>) -> Result<Option<usize>> {
        let space = RULES.newline.matched(source)?.unwrap_or_default();
        if !space.is_empty() {
            match tokens.last_mut() {
                Some(last) if space.len() == 1 => last.raw.push('\n'),
                _ => tokens.push(token(space, space, Kind::Space)),
            }
            return Ok(Some(space.len()));
        }
        let Some(next) = code(source)? else {
            return Ok(None);
        };
        let length = next.raw.len();
        match tokens.last_mut() {
            Some(last) if matches!(last.kind, Kind::Paragraph(_) | Kind::Text) => {
                self.extend(last, &next.raw, &next.text);
            }
            _ => tokens.push(next),
        }
        Ok(Some(length))
    }

    /// Blocks that come before link definitions in marked's order.
    fn next_block(&mut self, source: &str) -> Result<Option<Token>> {
        if let Some(found) = fences(source)? {
            return Ok(Some(found));
        }
        if let Some(found) = self.heading(source)? {
            return Ok(Some(found));
        }
        if let Some(raw) = RULES.hr.matched(source)? {
            return Ok(Some(token(raw.trim_end_matches('\n'), "", Kind::Rule)));
        }
        if let Some(found) = self.quote(source)? {
            return Ok(Some(found));
        }
        if let Some(found) = self.list(source)? {
            return Ok(Some(found));
        }
        let html = RULES.html.matched(source)?;
        Ok(html.map(|raw| token(raw, raw, Kind::Html)))
    }

    /// Continue a paragraph or text block with another line.
    fn extend(&mut self, last: &mut Token, raw: &str, text: &str) {
        last.raw.push('\n');
        last.raw.push_str(raw);
        last.text.push('\n');
        last.text.push_str(text);
        if let Some(source) = self.queue.last_mut() {
            source.clone_from(&last.text);
        }
    }

    fn definition_or_text(
        &mut self,
        source: &str,
        tokens: &mut Vec<Token>,
        clipped: &mut bool,
    ) -> Result<usize> {
        if let Some(length) = self.definition(source, tokens)? {
            return Ok(length);
        }
        if let Some(found) = self.table(source)? {
            return Ok(push(found, tokens));
        }
        if let Some(found) = RULES.lheading.captures(source)? {
            let inline = self.queue(group(&found, 1));
            let kind = Kind::Heading { inline };
            return Ok(push(
                token(group(&found, 0), group(&found, 1), kind),
                tokens,
            ));
        }
        if self.top
            && let Some(found) = RULES.paragraph.captures(source)?
        {
            let text = group(&found, 1);
            let text = text.strip_suffix('\n').unwrap_or(text);
            let raw = group(&found, 0);
            let joined = std::mem::take(clipped);
            match tokens.last_mut() {
                Some(last) if joined && matches!(last.kind, Kind::Paragraph(_)) => {
                    self.extend(last, raw, text);
                }
                _ => {
                    let kind = Kind::Paragraph(self.queue(text));
                    tokens.push(token(raw, text, kind));
                }
            }
            return Ok(raw.len());
        }
        let Some(raw) = RULES.block_text.matched(source)? else {
            return Ok(0);
        };
        match tokens.last_mut() {
            Some(last) if matches!(last.kind, Kind::Text) => self.extend(last, raw, raw),
            _ => {
                self.queue(raw);
                tokens.push(token(raw, raw, Kind::Text));
            }
        }
        Ok(raw.len())
    }

    fn definition(&mut self, source: &str, tokens: &mut [Token]) -> Result<Option<usize>> {
        let Some(found) = RULES.def.captures(source)? else {
            return Ok(None);
        };
        let raw = group(&found, 0);
        if let Some(last) = tokens.last_mut()
            && matches!(last.kind, Kind::Paragraph(_) | Kind::Text)
        {
            self.extend(last, raw, raw);
            return Ok(Some(raw.len()));
        }
        let href = group(&found, 2);
        let bare = href
            .strip_prefix('<')
            .and_then(|href| href.strip_suffix('>'));
        let title = group(&found, 3);
        let title = title.get(1..title.len().saturating_sub(1));
        let target = Target {
            href: unescape(bare.unwrap_or(href))?,
            title: unescape(title.unwrap_or_default())?,
        };
        let tag = js::split_space(&group(&found, 1).to_lowercase()).join(" ");
        self.links.entry(tag).or_insert_with(|| Rc::new(target));
        Ok(Some(raw.len()))
    }

    fn heading(&mut self, source: &str) -> Result<Option<Token>> {
        let Some(found) = RULES.heading.captures(source)? else {
            return Ok(None);
        };
        let mut text = js::trim(group(&found, 2));
        if text.ends_with('#') {
            let trimmed = text.trim_end_matches('#');
            if trimmed.is_empty() || trimmed.ends_with(' ') {
                text = js::trim(trimmed);
            }
        }
        let kind = Kind::Heading {
            inline: self.queue(text),
        };
        Ok(Some(token(group(&found, 0), text, kind)))
    }

    fn table(&mut self, source: &str) -> Result<Option<Token>> {
        let Some(found) = RULES.table.captures(source)? else {
            return Ok(None);
        };
        let delimiter = group(&found, 2);
        if !delimiter.contains([':', '|']) {
            return Ok(None);
        }
        let header = split_cells(group(&found, 1), None);
        let columns = delimiter.strip_prefix('|').unwrap_or(delimiter);
        let columns = match columns.trim_end_matches(' ').strip_suffix('|') {
            Some(columns) => columns,
            None => columns,
        };
        if header.len() != columns.split('|').count() {
            return Ok(None);
        }
        let count = header.len();
        let header = header.into_iter().map(|cell| self.queue(cell)).collect();
        let body = group(&found, 3);
        let mut rows = Vec::new();
        if !js::trim(body).is_empty() {
            let last = body.trim_end_matches([' ', '\t']);
            let body = last.strip_suffix('\n').unwrap_or(body);
            for row in body.split('\n') {
                let cells = split_cells(row, Some(count));
                rows.push(cells.into_iter().map(|cell| self.queue(cell)).collect());
            }
        }
        Ok(Some(token(
            group(&found, 0),
            "",
            Kind::Table { header, rows },
        )))
    }
}
