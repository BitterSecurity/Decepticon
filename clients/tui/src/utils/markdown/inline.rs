//! Inline Markdown: emphasis, links, code and plain text.

use std::collections::HashMap;
use std::rc::Rc;

use super::lexer::{Lexer, Target, after, unescape};
use super::patterns::{Failure, RULES, Result, group};
use crate::js;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Inline {
    Text(String),
    /// A character after a backslash.
    Escape(String),
    Html(String),
    Link {
        href: String,
        tokens: Vec<Self>,
    },
    Image {
        href: String,
        title: String,
        text: String,
    },
    Strong(Vec<Self>),
    Em(Vec<Self>),
    Code(String),
    Break,
    Del(Vec<Self>),
}

/// A token and how many bytes of the source it used.
type Found = Option<(Inline, usize)>;

/// Hide everything in which `*` and `_` have no meaning, keeping offsets.
fn mask(source: &str, links: &HashMap<String, Rc<Target>>) -> Result<String> {
    let mut masked = source.to_owned();
    let hide = |length: usize| format!("[{}]", "a".repeat(length.saturating_sub(2)));
    let mut start = 0;
    while !links.is_empty()
        && let Some(found) = RULES.reflink_search.captures_at(&masked, start)?
    {
        let Some(whole) = found.get(0) else { break };
        let range = whole.range();
        let text = whole.as_str();
        let label = text.rfind('[').map_or(text, |index| &text[index + 1..]);
        let known = links.contains_key(&label[..label.len().saturating_sub(1)]);
        start = range.end;
        if known {
            masked.replace_range(range.clone(), &hide(range.len()));
        }
    }
    start = 0;
    while let Some(found) = RULES.any_punctuation.captures_at(&masked, start)? {
        let Some(range) = found.get(0).map(|found| found.range()) else {
            break;
        };
        start = range.end;
        masked.replace_range(range.clone(), &"+".repeat(range.len()));
    }
    start = 0;
    while let Some(found) = RULES.block_skip.captures_at(&masked, start)? {
        let Some(range) = found.get(0).map(|found| found.range()) else {
            break;
        };
        start = range.end;
        masked.replace_range(range.clone(), &hide(range.len()));
    }
    Ok(masked)
}

/// Where the parenthesis closing a link destination is.
enum Paren {
    At(usize),
    Missing,
    None,
}

fn closing_paren(text: &str) -> Paren {
    if !text.contains(')') {
        return Paren::None;
    }
    let mut level = 0_usize;
    let mut chars = text.char_indices();
    while let Some((index, ch)) = chars.next() {
        match ch {
            '\\' => {
                chars.next();
            }
            '(' => level += 1,
            ')' if level == 0 => return Paren::At(index),
            ')' => level -= 1,
            _ => {}
        }
    }
    if level > 0 {
        Paren::Missing
    } else {
        Paren::None
    }
}

fn autolink(source: &str) -> Result<Found> {
    let Some(found) = RULES.autolink.captures(source)? else {
        return Ok(None);
    };
    let text = group(&found, 1);
    let scheme = if group(&found, 2) == "@" {
        "mailto:"
    } else {
        ""
    };
    Ok(Some((plain_link(text, scheme), group(&found, 0).len())))
}

fn plain_link(text: &str, scheme: &str) -> Inline {
    Inline::Link {
        href: format!("{scheme}{text}"),
        tokens: vec![Inline::Text(text.into())],
    }
}

/// Bare addresses, without the punctuation that ends a sentence.
fn url(source: &str) -> Result<Found> {
    let Some(found) = RULES.url.captures(source)? else {
        return Ok(None);
    };
    let mut text = group(&found, 0);
    if group(&found, 2) == "@" {
        return Ok(Some((plain_link(text, "mailto:"), text.len())));
    }
    loop {
        let shorter = RULES.backpedal.matched(text)?.unwrap_or_default();
        if shorter == text {
            break;
        }
        text = shorter;
    }
    let scheme = if group(&found, 1) == "www." {
        "http://"
    } else {
        ""
    };
    Ok(Some((plain_link(text, scheme), text.len())))
}

fn codespan(source: &str) -> Result<Found> {
    let Some(found) = RULES.codespan.captures(source)? else {
        return Ok(None);
    };
    let text = group(&found, 2).replace('\n', " ");
    let padded = text.contains(|ch| ch != ' ') && text.starts_with(' ') && text.ends_with(' ');
    let text = if padded {
        text[1..text.len() - 1].into()
    } else {
        text
    };
    Ok(Some((Inline::Code(text), group(&found, 0).len())))
}

fn is_alphanumeric(ch: char) -> bool {
    use std::sync::LazyLock;
    static LETTER: LazyLock<Option<regex::Regex>> =
        LazyLock::new(|| regex::Regex::new(r"^[\p{L}\p{N}]$").ok());
    LETTER
        .as_ref()
        .is_some_and(|letter| letter.is_match(ch.encode_utf8(&mut [0; 4])))
}

/// Space or punctuation, which may come before an opening delimiter.
fn is_boundary(ch: char) -> Result<bool> {
    if js::is_space(ch) {
        return Ok(true);
    }
    let escaped = format!("\\{ch}");
    Ok(!matches!(ch, '*' | '_') && RULES.any_punctuation.is_match(&escaped)?)
}

/// Characters outside the basic plane are half a character to the original, so
/// they count as neither punctuation nor letters.
fn previous(text: &str) -> Option<char> {
    let last = text.chars().last()?;
    Some(if last > '\u{ffff}' { '\u{1}' } else { last })
}

impl Lexer {
    pub(super) fn inline(&mut self, source: &str) -> Result<Vec<Inline>> {
        let masked = mask(source, &self.links)?;
        let mut tokens: Vec<Inline> = Vec::new();
        let mut rest = source;
        let mut before = None;
        while !rest.is_empty() {
            let masked = after(&masked, source.len() - rest.len());
            if let Some((token, length)) = self.next_inline(rest, masked, before)? {
                before = None;
                match (tokens.last_mut(), token) {
                    (Some(Inline::Text(last)), Inline::Text(text)) => last.push_str(&text),
                    (_, token) => tokens.push(token),
                }
                rest = after(rest, length);
                continue;
            }
            let Some(raw) = RULES
                .inline_text
                .matched(rest)?
                .filter(|raw| !raw.is_empty())
            else {
                return Err(Failure::Stuck);
            };
            if !raw.ends_with('_') {
                before = previous(raw);
            }
            match tokens.last_mut() {
                Some(Inline::Text(last)) => last.push_str(raw),
                _ => tokens.push(Inline::Text(raw.into())),
            }
            rest = after(rest, raw.len());
        }
        Ok(tokens)
    }

    fn next_inline(&mut self, source: &str, masked: &str, before: Option<char>) -> Result<Found> {
        if let Some(found) = RULES.escape.captures(source)? {
            let text = Inline::Escape(group(&found, 1).into());
            return Ok(Some((text, group(&found, 0).len())));
        }
        if let Some(raw) = RULES.tag.matched(source)? {
            return Ok(Some((self.tag(raw), raw.len())));
        }
        if let Some(found) = self.link(source)? {
            return Ok(Some(found));
        }
        if let Some(found) = self.reference(source)? {
            return Ok(Some(found));
        }
        if let Some(found) = self.emphasis(source, masked, before)? {
            return Ok(Some(found));
        }
        if let Some(found) = codespan(source)? {
            return Ok(Some(found));
        }
        if let Some(raw) = RULES.br.matched(source)? {
            return Ok(Some((Inline::Break, raw.len())));
        }
        // The check keeps the pattern from searching all of the text.
        if source.starts_with('~')
            && let Some(found) = RULES.del.captures(source)?
        {
            let tokens = self.inline(group(&found, 2))?;
            return Ok(Some((Inline::Del(tokens), group(&found, 0).len())));
        }
        if let Some(found) = autolink(source)? {
            return Ok(Some(found));
        }
        if self.in_link { Ok(None) } else { url(source) }
    }

    /// Addresses inside an HTML link are not linked again.
    fn tag(&mut self, raw: &str) -> Inline {
        let lower = raw.to_ascii_lowercase();
        if !self.in_link && lower.starts_with("<a ") {
            self.in_link = true;
        } else if self.in_link && lower.starts_with("</a>") {
            self.in_link = false;
        }
        Inline::Html(raw.into())
    }

    fn link(&mut self, source: &str) -> Result<Found> {
        let Some(found) = RULES.link.captures(source)? else {
            return Ok(None);
        };
        let (whole, label) = (group(&found, 0), group(&found, 1));
        let mut length = whole.len();
        let mut href = group(&found, 2);
        let mut title = group(&found, 3);
        let trimmed = js::trim(href);
        if trimmed.starts_with('<') {
            let Some(inner) = trimmed.strip_suffix('>') else {
                return Ok(None);
            };
            if (inner.len() - inner.trim_end_matches('\\').len()) % 2 == 1 {
                return Ok(None);
            }
        } else {
            match closing_paren(href) {
                Paren::Missing => return Ok(None),
                Paren::None => {}
                Paren::At(index) => {
                    let start = if whole.starts_with('!') { 5 } else { 4 };
                    href = &href[..index];
                    title = "";
                    let kept = js::len(label) + js::len(href) + start;
                    length = js::trim(&js::slice(whole, 0, kept)).len();
                }
            }
        }
        let title = title.get(1..title.len().saturating_sub(1));
        let mut href = js::trim(href);
        if href.starts_with('<') {
            href = href.get(1..href.len() - 1).unwrap_or_default();
        }
        let target = Target {
            href: unescape(href)?,
            title: unescape(title.unwrap_or_default())?,
        };
        Ok(Some((self.target(whole, label, &target)?, length)))
    }

    fn target(&mut self, whole: &str, label: &str, target: &Target) -> Result<Inline> {
        let text = label.replace("\\[", "[").replace("\\]", "]");
        self.in_link = true;
        let tokens = self.inline(&text)?;
        self.in_link = false;
        let href = target.href.clone();
        Ok(if whole.starts_with('!') {
            let title = target.title.clone();
            Inline::Image { href, title, text }
        } else {
            Inline::Link { href, tokens }
        })
    }

    /// `[text][label]` and `[label]`.
    fn reference(&mut self, source: &str) -> Result<Found> {
        let found = match RULES.reflink.captures(source)? {
            Some(found) => found,
            None => match RULES.nolink.captures(source)? {
                Some(found) => found,
                None => return Ok(None),
            },
        };
        let (whole, label) = (group(&found, 0), group(&found, 1));
        let name = match group(&found, 2) {
            "" => label,
            name => name,
        };
        let name = js::split_space(name).join(" ").to_lowercase();
        let Some(target) = self.links.get(&name).cloned() else {
            let first = whole.get(..1).unwrap_or_default();
            return Ok(Some((Inline::Text(first.into()), first.len())));
        };
        Ok(Some((self.target(whole, label, &target)?, whole.len())))
    }

    fn emphasis(&mut self, source: &str, masked: &str, before: Option<char>) -> Result<Found> {
        let Some(found) = RULES.em_strong_left.captures(source)? else {
            return Ok(None);
        };
        if found.get(3).is_some() && before.is_some_and(is_alphanumeric) {
            return Ok(None);
        }
        let punctuation = found.get(1).or_else(|| found.get(2)).is_some();
        if let (true, Some(before)) = (punctuation, before)
            && !is_boundary(before)?
        {
            return Ok(None);
        }
        let left = group(&found, 0).chars().count() - 1;
        let Some((length, right)) = closing_run(source, masked, left)? else {
            return Ok(None);
        };
        let raw = &source[..length];
        let size = if left.min(right) % 2 == 1 { 1 } else { 2 };
        let tokens = self.inline(&raw[size..raw.len() - size])?;
        let token = if size == 1 {
            Inline::Em(tokens)
        } else {
            Inline::Strong(tokens)
        };
        Ok(Some((token, length)))
    }
}

/// Find the run that closes `left` opening delimiters. Returns the length of
/// the whole emphasis and how many closing delimiters it uses.
fn closing_run(source: &str, masked: &str, left: usize) -> Result<Option<(usize, usize)>> {
    let pattern = if source.starts_with('*') {
        &RULES.em_strong_right_star
    } else {
        &RULES.em_strong_right_underscore
    };
    let text = after(masked, left);
    let (mut open, mut middle, mut start) = (left, 0, 0);
    while let Some(found) = pattern.captures_at(text, start)? {
        let Some(whole) = found.get(0) else { break };
        start = whole.end();
        let runs = (1..=6).map(|index| (index, group(&found, index).len()));
        let Some((side, run)) = runs.into_iter().find(|(_, run)| *run > 0) else {
            continue;
        };
        if matches!(side, 3 | 4) {
            open += run;
            continue;
        }
        if matches!(side, 5 | 6) && !left.is_multiple_of(3) && (left + run).is_multiple_of(3) {
            middle += run;
            continue;
        }
        if open > run {
            open -= run;
            continue;
        }
        let used = run.min(open + middle);
        let first = whole.as_str().chars().next().map_or(0, char::len_utf8);
        return Ok(Some((left + whole.start() + first + used, used)));
    }
    Ok(None)
}
