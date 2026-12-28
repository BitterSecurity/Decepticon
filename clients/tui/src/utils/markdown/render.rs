//! Terminal output for parsed Markdown, as marked-terminal writes it.

use super::emoji::EMOJI;
use super::inline::Inline;
use super::lexer::{Document, Kind, List, Token};
use super::patterns::TEXT;
use super::reflow::reflow;
use super::support::Options;
use super::table;
use crate::js;
use crate::ui::encase;

const TAB: &str = "    ";
const CELL_END: &str = "^*||*^";
const ROW_EDGE: &str = "*|*|*|*";
/// Colons in code, which must not name emoji.
const COLON: &str = "*#COLON|*";

pub struct Renderer<'a> {
    pub document: &'a Document,
    pub options: Options,
}

fn section(text: &str) -> String {
    format!("{text}\n\n")
}

/// Indent every line of text that is not empty.
fn indent(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    let separator = format!("\n{TAB}");
    TAB.to_owned() + &text.split('\n').collect::<Vec<_>>().join(&separator)
}

fn emoji(text: &str) -> String {
    TEXT.emoji_name.replace_with(text, |name| {
        let index = EMOJI.binary_search_by(|(known, _)| (*known).cmp(name));
        let (_, emoji) = EMOJI.get(index.ok()?)?;
        Some(format!("{emoji} "))
    })
}

fn transform(text: &str) -> String {
    emoji(text)
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace(COLON, ":")
}

/// The original replaces the first break by a pattern instead of its text.
fn fix_break(text: &str) -> String {
    text.replacen('\r', r"/\n/g", 1)
}

/// `util.styleText("bold", text)`.
fn bold(text: &str) -> String {
    let (open, close) = ("\x1b[1m", "\x1b[22m");
    let (body, end) = match text.strip_suffix(close) {
        Some(body) => (body, close),
        None => (text, ""),
    };
    let body = body.replace(close, &format!("{close}{open}"));
    format!("{open}{body}{end}{close}")
}

/// A line that starts a list item.
fn is_item(line: &str) -> bool {
    let line = line.trim_start_matches(TAB);
    let digits = line.trim_start_matches(|ch: char| ch.is_ascii_digit());
    line.starts_with('*') || (digits.len() < line.len() && digits.starts_with('.'))
}

/// Give items their marker and align the lines below them.
fn mark_items(body: &str, ordered: bool) -> String {
    let mut number = 0_usize;
    let mut lines = Vec::new();
    for line in js::trim(body).split('\n').filter(|line| !line.is_empty()) {
        lines.push(match (is_item(line), ordered) {
            (true, true) => {
                number += 1;
                line.replacen("* ", &format!("{number}. "), 1)
            }
            (true, false) => line.into(),
            (false, true) => " ".repeat(format!("{number}. ").len()) + line,
            (false, false) => format!("  {line}"),
        });
    }
    lines.join("\n")
}

/// Indent the lines that have text.
fn indent_lines(text: &str) -> String {
    let has_text =
        |line: &str| !line.is_empty() && !line.starts_with(['\r', '\u{2028}', '\u{2029}']);
    let indent = |line| {
        if has_text(line) {
            format!("{TAB}{line}")
        } else {
            line.into()
        }
    };
    text.split('\n').map(indent).collect::<Vec<_>>().join("\n")
}

/// Split table text into rows. An image ends its line, and so its row.
fn table_rows(text: &str) -> Vec<Vec<String>> {
    let row = |line: &str| {
        let line = line.replace(ROW_EDGE, "");
        let mut cells: Vec<String> = line.split(CELL_END).map(str::to_owned).collect();
        cells.pop();
        cells
    };
    text.split('\n')
        .filter(|line| !line.is_empty())
        .map(row)
        .collect()
}

fn checkbox(checked: bool) -> &'static str {
    if checked { "[X]  " } else { "[ ]  " }
}

impl Renderer<'_> {
    fn style(&self, text: String, code: &str, close: u32) -> String {
        if self.options.styles {
            encase(text, code, close)
        } else {
            text
        }
    }

    fn reset(&self, text: String) -> String {
        self.style(text, "0", 0)
    }

    fn reflow(&self, text: &str) -> String {
        reflow(text, self.options.width())
    }

    /// Render blocks. `top` makes paragraphs of plain text.
    pub fn blocks(&self, tokens: &[Token], top: bool) -> String {
        let texts = tokens.iter().map(|token| match token.kind {
            Kind::Text => Block::Text(token.text.clone()),
            _ => Block::Other(self.block(token)),
        });
        self.join(texts, top)
    }

    /// Texts that follow each other are lines of one paragraph.
    fn join(&self, blocks: impl Iterator<Item = Block>, top: bool) -> String {
        let mut output = String::new();
        let mut text: Option<String> = None;
        for block in blocks.chain([Block::Other(String::new())]) {
            match (block, &mut text) {
                (Block::Text(line), Some(text)) => {
                    text.push('\n');
                    text.push_str(&line);
                }
                (Block::Text(line), None) => text = Some(line),
                (Block::Other(block), pending) => {
                    match pending.take() {
                        Some(text) if top => output.push_str(&self.paragraph(&text)),
                        Some(text) => output.push_str(&text),
                        None => {}
                    }
                    output.push_str(&block);
                }
            }
        }
        output
    }

    fn block(&self, token: &Token) -> String {
        match &token.kind {
            Kind::Space => String::new(),
            Kind::Rule => {
                let line = "-".repeat(self.options.width() - 1);
                section(&self.reset(line))
            }
            Kind::Heading { inline } => self.heading(*inline),
            Kind::Code => section(&indent(&token.text)),
            Kind::Table { header, rows } => self.table(header, rows),
            Kind::Quote(tokens) => {
                let quote = indent(js::trim(&self.blocks(tokens, true)));
                let quote = self.style(quote, "3", 23);
                section(&self.style(quote, "90", 39))
            }
            Kind::List(list) => self.list(list),
            Kind::Html | Kind::Text => token.text.clone(),
            Kind::Paragraph(inline) => self.paragraph(&self.inline_at(*inline)),
        }
    }

    fn heading(&self, inline: usize) -> String {
        let text = self.reflow(&transform(&self.inline_at(inline)));
        section(&if self.options.headings {
            bold(&text)
        } else {
            text
        })
    }

    fn paragraph(&self, text: &str) -> String {
        section(&self.reflow(&self.reset(transform(text))))
    }

    fn list(&self, list: &List) -> String {
        let mut body = String::new();
        for item in &list.items {
            let text = self.item(&item.tokens, item.checked, list.loose);
            let text = if text.contains('\n') {
                js::trim(&text)
            } else {
                &text
            };
            body.push_str("\n* ");
            body.push_str(&self.reset(transform(text)));
        }
        let body = indent_lines(&mark_items(&body, list.ordered));
        let nested = format!("$1\n{TAB}$2$3");
        section(&TEXT.joined_item.replace(&body, &nested))
    }

    fn item(&self, tokens: &[Token], checked: Option<bool>, loose: bool) -> String {
        let Some(mark) = checked.map(checkbox) else {
            return self.blocks(tokens, loose);
        };
        if !loose {
            return mark.to_owned() + &self.blocks(tokens, false);
        }
        // The item starts with plain text, never with a paragraph.
        let blocks = tokens.iter().map(|token| match token.kind {
            Kind::Text => Block::Text(token.text.clone()),
            _ => Block::Other(self.block(token)),
        });
        self.join([Block::Text(mark.into())].into_iter().chain(blocks), true)
    }

    fn table(&self, header: &[usize], rows: &[Vec<usize>]) -> String {
        let row = |cells: &[usize]| {
            let cells: String = cells
                .iter()
                .map(|cell| self.inline_at(*cell) + CELL_END)
                .collect();
            format!("{ROW_EDGE}{cells}{ROW_EDGE}\n")
        };
        let body: String = rows.iter().map(|cells| row(cells)).collect();
        let mut lines = table_rows(&row(header));
        lines.truncate(1);
        let has_header = lines.first().is_some_and(|cells| !cells.is_empty());
        if !has_header {
            lines.clear();
        }
        lines.extend(table_rows(&transform(&body)));
        section(&self.reset(table::draw(&lines, has_header, self.options.tables)))
    }

    fn inline_tokens(&self, index: usize) -> &[Inline] {
        self.document.inline.get(index).map_or(&[], Vec::as_slice)
    }

    fn inline_at(&self, index: usize) -> String {
        self.inline(self.inline_tokens(index))
    }

    fn inline(&self, tokens: &[Inline]) -> String {
        tokens.iter().map(|token| self.span(token)).collect()
    }

    fn span(&self, token: &Inline) -> String {
        match token {
            Inline::Text(text) | Inline::Escape(text) | Inline::Html(text) => text.clone(),
            Inline::Code(text) => text.replace(':', COLON),
            Inline::Break => "\r".into(),
            Inline::Strong(tokens) => self.style(self.inline(tokens), "1", 22),
            Inline::Em(tokens) => self.style(fix_break(&self.inline(tokens)), "3", 23),
            Inline::Del(tokens) => {
                let text = self.style(self.inline(tokens), "9", 29);
                let text = self.style(text, "90", 39);
                self.style(text, "2", 22)
            }
            Inline::Link { href, tokens } => self.link(href, &self.inline(tokens)),
            Inline::Image { href, title, text } if title.is_empty() => {
                format!("![{text}]({href})\n")
            }
            Inline::Image { href, title, text } => format!("![{text} – {title}]({href})\n"),
        }
    }

    fn link(&self, href: &str, text: &str) -> String {
        if self.options.links {
            let text = if text.is_empty() {
                href.into()
            } else {
                emoji(text)
            };
            let open = self.escape(&format!("\x1b]8;;{}\x07", href.replace('+', "%20")));
            return format!("{open}{text}{}", self.escape("\x1b]8;;\x07"));
        }
        if text.is_empty() || text == href {
            href.into()
        } else {
            format!("{} ({href})", emoji(text))
        }
    }

    /// Pass a sequence through tmux.
    fn escape(&self, sequence: &str) -> String {
        if self.options.tmux {
            let sequence = sequence.replace('\x1b', "\x1b\x1b");
            format!("\x1bPtmux;{sequence}\x1b\\")
        } else {
            sequence.into()
        }
    }
}

enum Block {
    Text(String),
    Other(String),
}
