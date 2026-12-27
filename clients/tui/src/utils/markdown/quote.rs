//! Block quotes, including lines that continue a nested block lazily.

use super::lexer::{Kind, Lexer, Token, after};
use super::patterns::{RULES, Result};

fn marker(line: &str) -> Option<&str> {
    let spaces = line.bytes().take_while(|byte| *byte == b' ').count();
    (spaces <= 3)
        .then(|| line[spaces..].strip_prefix('>'))
        .flatten()
}

/// A line that would underline a heading if it were not lazily continued.
fn is_underline(line: &str) -> bool {
    let spaces = line.bytes().take_while(|byte| *byte == b' ').count();
    let body = line[spaces.min(3)..].trim_end_matches(' ');
    !body.is_empty()
        && (body.bytes().all(|byte| byte == b'=') || body.bytes().all(|byte| byte == b'-'))
}

/// Remove the markers from the quoted lines.
fn unquote(lines: &[&str]) -> String {
    let mut output = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        if index > 0 && is_underline(line) {
            let spaces = line.bytes().take_while(|byte| *byte == b' ').count();
            output.push(format!("    {}", &line[spaces.min(3)..]));
            continue;
        }
        let body =
            marker(line).map_or(*line, |body| body.strip_prefix([' ', '\t']).unwrap_or(body));
        output.push(body.into());
    }
    output.join("\n")
}

/// The lines up to the first unquoted line after a quoted one.
fn leading_lines(lines: &[&str]) -> usize {
    let lazy = lines
        .iter()
        .take_while(|line| marker(line).is_none())
        .count();
    let quoted = lines[lazy..]
        .iter()
        .take_while(|line| marker(line).is_some())
        .count();
    lazy + quoted
}

impl Lexer {
    pub(super) fn quote(&mut self, source: &str) -> Result<Option<Token>> {
        let Some(found) = RULES.blockquote.matched(source)? else {
            return Ok(None);
        };
        let mut pending: String = found.trim_end_matches('\n').into();
        let mut raw = String::new();
        let mut tokens: Vec<Token> = Vec::new();
        loop {
            let lines: Vec<&str> = pending.split('\n').collect();
            let count = leading_lines(&lines);
            let current = lines[..count].join("\n");
            let rest = lines[count..].join("\n");
            let text = unquote(&lines[..count]);
            raw = if raw.is_empty() {
                current
            } else {
                raw + "\n" + &current
            };
            let top = std::mem::replace(&mut self.top, true);
            self.blocks_into(&text, &mut tokens, true)?;
            self.top = top;
            if count == lines.len() {
                break;
            }
            match self.continue_block(&mut tokens, &rest, &mut raw)? {
                Next::Done => break,
                Next::Lines(lines) => pending = lines,
            }
        }
        Ok(Some(Token {
            raw,
            text: String::new(),
            kind: Kind::Quote(tokens),
        }))
    }

    /// Read the remaining lines as part of a nested quote or list.
    fn continue_block(
        &mut self,
        tokens: &mut [Token],
        rest: &str,
        raw: &mut String,
    ) -> Result<Next> {
        let Some(last) = tokens.last_mut() else {
            return Ok(Next::Lines(rest.into()));
        };
        let source = format!("{}\n{rest}", last.raw);
        let next = match last.kind {
            Kind::Code => return Ok(Next::Done),
            Kind::Quote(_) => self.quote(&source)?,
            Kind::List(_) => self.list(&source)?,
            _ => return Ok(Next::Lines(rest.into())),
        };
        let Some(next) = next else {
            return Ok(Next::Done);
        };
        raw.truncate(raw.len().saturating_sub(last.raw.len()));
        raw.push_str(&next.raw);
        let is_list = matches!(next.kind, Kind::List(_));
        let remaining = after(&source, next.raw.len()).to_owned();
        *last = next;
        Ok(if is_list {
            Next::Lines(remaining)
        } else {
            Next::Done
        })
    }
}

enum Next {
    Done,
    Lines(String),
}
