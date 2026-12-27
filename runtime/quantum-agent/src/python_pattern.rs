//! Python `re.compile` for patterns that a caller supplies.
//!
//! [`crate::python_text::regex`] is for fixed patterns. This one reads the pattern
//! by Python's rules, so that what Python refuses is refused here with the same
//! message, and what both accept means the same.

mod class;
mod group;
mod width;

use std::collections::HashMap;

use fancy_regex::{Regex, RegexBuilder};

use group::Group;
use width::{Width, Widths};

/// Python's `\w` for `str` patterns, as the inside of a class.
const WORD: &str = r"\p{L}\p{N}_";
/// Python's `\s`, which also takes the ASCII separators.
const SPACE: &str = r"\s\x1c-\x1f";
/// Python folds these two to `i` when it ignores case; Rust does not.
const DOTTED_I: &str = "\u{130}\u{131}";
/// Steps before a search that backtracks is given up as failed.
const BACKTRACK_LIMIT: usize = 1_000_000;

/// Python `re.compile(pattern, re.IGNORECASE | re.DOTALL)`, or `str(re.error)`.
pub(crate) fn compile(pattern: &str) -> Result<Regex, String> {
    let translated = Reader::new(pattern).translate()?;
    RegexBuilder::new(&translated)
        .case_insensitive(true)
        .dot_matches_new_line(true)
        .backtrack_limit(BACKTRACK_LIMIT)
        .build()
        .map_err(|error| error.to_string())
}

/// What a quantifier would repeat.
#[derive(Clone, Copy, PartialEq)]
enum Last {
    Nothing,
    Item,
    Repeated,
}

/// The flags that change how the pattern is read.
#[derive(Clone, Copy, Default)]
struct Flags {
    multiline: bool,
    verbose: bool,
    /// Whether `(?-i:` turned the ignored case back on.
    exact_case: bool,
}

struct Reader {
    pattern: Vec<char>,
    at: usize,
    global_flags: String,
    out: String,
    last: Last,
    open: Vec<Group>,
    groups: usize,
    names: Vec<(String, usize)>,
    widths: Widths,
    /// The width of each closed capture group, by its number.
    group_widths: HashMap<usize, Width>,
    /// The groups there were at the start of the outermost look-behind.
    look_behind: Option<usize>,
    /// Python finds a look-behind of variable width only after reading everything.
    variable_look_behind: bool,
    /// Conditions on a group that has not started: its number and where.
    later_groups: Vec<(usize, usize)>,
    flags: Flags,
}

impl Reader {
    fn new(pattern: &str) -> Self {
        Self {
            pattern: pattern.chars().collect(),
            at: 0,
            global_flags: String::new(),
            out: String::new(),
            last: Last::Nothing,
            open: Vec::new(),
            groups: 0,
            names: Vec::new(),
            widths: Widths::default(),
            group_widths: HashMap::new(),
            look_behind: None,
            variable_look_behind: false,
            later_groups: Vec::new(),
            flags: Flags::default(),
        }
    }

    /// Python `str(re.error(message, pattern, at))`.
    fn error(&self, message: impl std::fmt::Display, at: usize) -> String {
        if !self.pattern.contains(&'\n') {
            return format!("{message} at position {at}");
        }
        let before = &self.pattern[..at.min(self.pattern.len())];
        let line = before.iter().filter(|ch| **ch == '\n').count() + 1;
        let column = match before.iter().rposition(|ch| *ch == '\n') {
            Some(newline) => at - newline,
            None => at + 1,
        };
        format!("{message} at position {at} (line {line}, column {column})")
    }

    fn peek(&self) -> Option<char> {
        self.pattern.get(self.at).copied()
    }

    fn next(&mut self) -> Option<char> {
        let ch = self.peek();
        self.at += usize::from(ch.is_some());
        ch
    }

    fn eat(&mut self, wanted: char) -> bool {
        let found = self.peek() == Some(wanted);
        self.at += usize::from(found);
        found
    }

    fn slice(&self, from: usize, to: usize) -> String {
        let to = to.min(self.pattern.len());
        self.pattern[from.min(to)..to].iter().collect()
    }

    fn literal(&mut self, ch: char) {
        if !self.flags.exact_case && class::folds_to_i(ch) {
            self.out.push_str(&format!("[i{DOTTED_I}]"));
        } else {
            let mut text = [0; 4];
            self.out
                .push_str(&fancy_regex::escape(ch.encode_utf8(&mut text)));
        }
        self.item(Width::ONE);
    }

    /// Something that a quantifier can repeat.
    fn item(&mut self, width: Width) {
        self.widths.item(width);
        self.last = Last::Item;
    }

    /// Something of no width, which Python does not repeat.
    fn assertion(&mut self, text: &str) {
        self.out.push_str(text);
        self.last = Last::Nothing;
    }

    fn translate(mut self) -> Result<String, String> {
        while let Some(ch) = self.next() {
            let start = self.at - 1;
            if self.flags.verbose && self.skipped(ch) {
                continue;
            }
            match ch {
                '\\' => self.escape(start)?,
                '[' => self.class(start)?,
                '(' => self.group(start)?,
                ')' => self.close(start)?,
                '|' => self.alternative(start)?,
                '^' => self.assertion("^"),
                '$' if self.flags.multiline => self.assertion(r"(?=\n|\z)"),
                '$' => self.assertion(r"(?=\n?\z)"),
                '*' => self.repeat(start, "*", 0, u64::MAX)?,
                '+' => self.repeat(start, "+", 1, u64::MAX)?,
                '?' => self.repeat(start, "?", 0, 1)?,
                '{' => self.counted(start)?,
                '.' => {
                    self.out.push('.');
                    self.item(Width::ONE);
                }
                _ => self.literal(ch),
            }
        }
        self.finish()
    }

    fn finish(self) -> Result<String, String> {
        if let Some(group) = self.open.last() {
            return Err(self.error("missing ), unterminated subpattern", group.start));
        }
        let mut later = self.later_groups.iter();
        if let Some((number, at)) = later.find(|(number, _)| *number > self.groups) {
            return Err(self.error(format!("invalid group reference {number}"), *at));
        }
        if self.variable_look_behind {
            return Err("look-behind requires fixed-width pattern".into());
        }
        Ok(self.global_flags + &self.out)
    }

    /// Skips the spaces and comments of a verbose pattern.
    fn skipped(&mut self, ch: char) -> bool {
        if ch == '#' {
            while self.next().is_some_and(|ch| ch != '\n') {}
        }
        matches!(ch, '#' | ' ' | '\t' | '\n' | '\r' | '\u{b}' | '\u{c}')
    }

    // ── Quantifiers ─────────────────────────────────────────────────────────

    fn repeat(
        &mut self,
        start: usize,
        quantifier: &str,
        least: u64,
        most: u64,
    ) -> Result<(), String> {
        match self.last {
            Last::Nothing => return Err(self.error("nothing to repeat", start)),
            Last::Repeated => return Err(self.error("multiple repeat", start)),
            Last::Item => self.out.push_str(quantifier),
        }
        if self.eat('?') {
            self.out.push('?');
        } else if self.eat('+') {
            self.out.push('+');
        }
        self.widths.repeat(Width { least, most });
        self.last = Last::Repeated;
        Ok(())
    }

    fn digits(&mut self) -> String {
        let start = self.at;
        while self.peek().is_some_and(|ch| ch.is_ascii_digit()) {
            self.at += 1;
        }
        self.slice(start, self.at)
    }

    /// `{m}`, `{m,}`, `{,n}` or `{m,n}`. Any other brace is an ordinary character.
    fn counted(&mut self, start: usize) -> Result<(), String> {
        let least = self.digits();
        let ranged = self.eat(',');
        let most = if ranged { self.digits() } else { least.clone() };
        let given = ranged || !least.is_empty();
        if !given || !self.eat('}') {
            self.at = start + 1;
            self.literal('{');
            return Ok(());
        }
        let count = |digits: &str, absent| match digits {
            "" => absent,
            digits => digits.parse().unwrap_or(u64::MAX),
        };
        let (fewest, largest) = (count(&least, 0), count(&most, u64::MAX));
        if largest < fewest {
            return Err(self.error("min repeat greater than max repeat", start + 1));
        }
        let quantifier = match ranged {
            true => format!("{{{fewest},{most}}}"),
            false => format!("{{{fewest}}}"),
        };
        self.repeat(start, &quantifier, fewest, largest)
    }

    // ── Escapes outside a class ─────────────────────────────────────────────

    fn escape(&mut self, start: usize) -> Result<(), String> {
        let Some(ch) = self.next() else {
            return Err(self.error("bad escape (end of pattern)", start));
        };
        match ch {
            'A' => self.assertion(r"\A"),
            'Z' => self.assertion(r"\z"),
            'b' => self.assertion(&format!(
                "(?:(?<=[{WORD}])(?![{WORD}])|(?<![{WORD}])(?=[{WORD}]))"
            )),
            'B' => self.assertion(&format!(
                "(?:(?<=[{WORD}])(?=[{WORD}])|(?<![{WORD}])(?![{WORD}]))"
            )),
            '1'..='9' => self.reference(start, ch)?,
            _ => match class::category(ch) {
                Some(category) => {
                    self.out.push_str(&category);
                    self.item(Width::ONE);
                }
                None => {
                    let ch = self.escaped_char(start, ch)?;
                    self.literal(ch);
                }
            },
        }
        Ok(())
    }

    /// `\1` to `\99`, or three octal digits for a character.
    fn reference(&mut self, start: usize, first: char) -> Result<(), String> {
        let digits = self.slice(start + 1, start + 4);
        if digits.len() == 3 && digits.chars().all(|ch| ch.is_digit(8)) {
            let ch = self.octal(start, 3)?;
            self.literal(ch);
            return Ok(());
        }
        let mut number = first.to_digit(10).unwrap_or_default() as usize;
        if let Some(second) = self.peek().and_then(|ch| ch.to_digit(10)) {
            number = number * 10 + second as usize;
            self.at += 1;
        }
        if number > self.groups {
            return Err(self.error(format!("invalid group reference {number}"), start + 1));
        }
        self.check_closed(number, start)?;
        self.out.push_str(&format!("(?:\\{number})"));
        self.item(self.group_widths[&number]);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
