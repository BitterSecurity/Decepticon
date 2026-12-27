//! Groups, look-arounds, conditions and flags.

use super::width::{Width, Widths};
use super::{Flags, Reader};
use crate::python_value::python_repr_str;

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Plain,
    Capture,
    LookAhead,
    LookBehind,
    Condition,
}

/// A group that has not ended.
pub(super) struct Group {
    pub(super) start: usize,
    kind: Kind,
    /// The number of a capture group.
    number: usize,
    flags: Flags,
    /// The width of what stands before it in the group around it.
    outer: Widths,
    /// The value of `Reader::look_behind` to go back to.
    look_behind: Option<usize>,
}

impl Reader {
    fn open(&mut self, start: usize, text: &str, kind: Kind) {
        self.groups += usize::from(kind == Kind::Capture);
        self.open.push(Group {
            start,
            kind,
            number: self.groups,
            flags: self.flags,
            outer: std::mem::take(&mut self.widths),
            look_behind: self.look_behind,
        });
        if kind == Kind::LookBehind && self.look_behind.is_none() {
            self.look_behind = Some(self.groups);
        }
        // Python can repeat a look-around. Here it must be one of two choices, so
        // the other one never matches.
        if matches!(kind, Kind::LookAhead | Kind::LookBehind) {
            self.out.push_str("(?:");
        }
        self.assertion(text);
    }

    pub(super) fn close(&mut self, start: usize) -> Result<(), String> {
        let Some(group) = self.open.pop() else {
            return Err(self.error("unbalanced parenthesis", start));
        };
        let widths = std::mem::replace(&mut self.widths, group.outer);
        let width = widths.total(group.kind == Kind::Condition);
        self.flags = group.flags;
        self.look_behind = group.look_behind;
        let looks = matches!(group.kind, Kind::LookAhead | Kind::LookBehind);
        self.out.push_str(if looks { ")|(?!))" } else { ")" });
        if group.kind == Kind::LookBehind {
            self.variable_look_behind |= !width.fixed();
        }
        if group.kind == Kind::Capture {
            self.group_widths.insert(group.number, width);
        }
        self.item(if looks { Width::default() } else { width });
        Ok(())
    }

    pub(super) fn alternative(&mut self, start: usize) -> Result<(), String> {
        let condition = self.open.last().map(|group| group.kind) == Some(Kind::Condition);
        if condition && self.widths.branches() == 2 {
            let message = "conditional backref with more than two branches";
            return Err(self.error(message, start));
        }
        self.widths.next_branch();
        self.assertion("|");
        Ok(())
    }

    /// Refuses a reference to a group that is still open, or that belongs to the
    /// look-behind around the reference.
    pub(super) fn check_closed(&self, number: usize, at: usize) -> Result<(), String> {
        if number <= self.groups && !self.group_widths.contains_key(&number) {
            return Err(self.error("cannot refer to an open group", at));
        }
        if self.look_behind.is_some_and(|groups| number > groups) {
            let message = "cannot refer to group defined in the same lookbehind subpattern";
            return Err(self.error(message, self.at));
        }
        Ok(())
    }

    pub(super) fn group(&mut self, start: usize) -> Result<(), String> {
        if !self.eat('?') {
            self.open(start, "(", Kind::Capture);
            return Ok(());
        }
        let Some(kind) = self.next() else {
            return Err(self.error("unexpected end of pattern", self.at));
        };
        match kind {
            'P' => self.named(start),
            ':' | '>' => {
                self.open(start, &format!("(?{kind}"), Kind::Plain);
                Ok(())
            }
            '=' | '!' => {
                self.open(start, &format!("(?{kind}"), Kind::LookAhead);
                Ok(())
            }
            '<' => self.look_behind(start),
            '#' => self.comment(start),
            '(' => self.conditional(start),
            _ if kind == '-' || kind.is_ascii_alphabetic() => {
                self.at -= 1;
                self.flags(start)
            }
            _ => Err(self.error(format!("unknown extension ?{kind}"), start + 1)),
        }
    }

    fn look_behind(&mut self, start: usize) -> Result<(), String> {
        match self.next() {
            Some(kind @ ('=' | '!')) => {
                self.open(start, &format!("(?<{kind}"), Kind::LookBehind);
                Ok(())
            }
            Some(other) => Err(self.error(format!("unknown extension ?<{other}"), start + 1)),
            None => Err(self.error("unexpected end of pattern", self.at)),
        }
    }

    fn comment(&mut self, start: usize) -> Result<(), String> {
        while let Some(ch) = self.next() {
            if ch == ')' {
                return Ok(());
            }
        }
        Err(self.error("missing ), unterminated comment", start))
    }

    /// Text up to `end`, which Python calls `what` in its errors.
    fn until(&mut self, end: char, what: &str) -> Result<String, String> {
        let start = self.at;
        while let Some(ch) = self.next() {
            if ch == end && self.at - 1 > start {
                return Ok(self.slice(start, self.at - 1));
            }
            if ch == end {
                return Err(self.error(format!("missing {what}"), start));
            }
        }
        if start == self.pattern.len() {
            return Err(self.error(format!("missing {what}"), start));
        }
        Err(self.error(format!("missing {end}, unterminated name"), start))
    }

    fn check_name(&self, name: &str, at: usize) -> Result<(), String> {
        let mut chars = name.chars();
        let first = chars
            .next()
            .is_some_and(|ch| ch.is_alphabetic() || ch == '_');
        if first && chars.all(|ch| ch.is_alphanumeric() || ch == '_') {
            return Ok(());
        }
        let shown = python_repr_str(name);
        Err(self.error(format!("bad character in group name {shown}"), at))
    }

    /// The number of a group that has started.
    fn known(&self, name: &str, at: usize) -> Result<usize, String> {
        self.check_name(name, at)?;
        if let Some((_, number)) = self.names.iter().find(|(known, _)| known == name) {
            return Ok(*number);
        }
        let shown = python_repr_str(name);
        Err(self.error(format!("unknown group name {shown}"), at))
    }

    fn named(&mut self, start: usize) -> Result<(), String> {
        let kind = self.next();
        let at = self.at;
        match kind {
            Some('<') => {
                let name = self.until('>', "group name")?;
                self.check_name(&name, at)?;
                let number = self.groups + 1;
                if let Some((_, earlier)) = self.names.iter().find(|(known, _)| *known == name) {
                    let shown = python_repr_str(&name);
                    let message = format!(
                        "redefinition of group name {shown} as group {number}; was group {earlier}"
                    );
                    return Err(self.error(message, at));
                }
                self.open(start, &format!("(?P<{name}>"), Kind::Capture);
                self.names.push((name, number));
                Ok(())
            }
            Some('=') => {
                let name = self.until(')', "group name")?;
                let number = self.known(&name, at)?;
                self.check_closed(number, at)?;
                self.out.push_str(&format!("(?P={name})"));
                self.item(self.group_widths[&number]);
                Ok(())
            }
            Some(other) => Err(self.error(format!("unknown extension ?P{other}"), start + 1)),
            None => Err(self.error("unexpected end of pattern", at)),
        }
    }

    fn conditional(&mut self, start: usize) -> Result<(), String> {
        let at = self.at;
        let name = self.until(')', "group name")?;
        let number = if name.bytes().all(|byte| byte.is_ascii_digit()) {
            let number = name.parse().unwrap_or(usize::MAX);
            if number == 0 {
                return Err(self.error("bad group number", at));
            }
            self.later_groups.push((number, at));
            number
        } else {
            self.known(&name, at)?
        };
        if self.look_behind.is_some() {
            self.check_closed(number, self.at)?;
        }
        if number <= self.groups && !self.group_widths.contains_key(&number) {
            // Python reads the group's last round here, which the library does not.
            return Err(self.error("a condition on an open group is not supported", at));
        }
        self.open(start, &format!("(?({name})"), Kind::Condition);
        Ok(())
    }

    /// The letters after `(?`, which may turn flags off after a `-`.
    fn flag_letters(&mut self, start: usize) -> Result<String, String> {
        let from = self.at;
        while self
            .peek()
            .is_some_and(|ch| ch == '-' || ch.is_alphabetic())
        {
            self.at += 1;
        }
        let flags = self.slice(from, self.at);
        match flags.chars().position(|ch| !"-aiLmsux".contains(ch)) {
            Some(0) => {
                let unknown = self.pattern[from];
                Err(self.error(format!("unknown extension ?{unknown}"), start + 1))
            }
            Some(index) => Err(self.error("unknown flag", from + index)),
            None if flags.contains(['a', 'L']) => {
                Err(self.error("the ASCII and locale flags are not supported", from))
            }
            None => Ok(flags),
        }
    }

    /// `(?flags)` at the start, or `(?flags-flags:` anywhere.
    fn flags(&mut self, start: usize) -> Result<(), String> {
        let flags = self.flag_letters(start)?;
        let (on, off) = flags.split_once('-').unwrap_or((&flags, ""));
        let set = |flag, before| (before || on.contains(flag)) && !off.contains(flag);
        let changed = Flags {
            multiline: set('m', self.flags.multiline),
            verbose: set('x', self.flags.verbose),
            exact_case: !set('i', !self.flags.exact_case),
        };
        // The translation has no spaces or comments left to skip.
        let kept = flags.replace(['u', 'x'], "");
        let kept = kept.trim_end_matches('-');
        match self.next() {
            Some(')') if off.is_empty() && !flags.contains('-') => {
                if !self.out.is_empty() {
                    let message = "global flags not at the start of the expression";
                    return Err(self.error(message, start));
                }
                self.flags = changed;
                if !kept.is_empty() {
                    self.global_flags.push_str(&format!("(?{kept})"));
                }
                Ok(())
            }
            Some(':') => {
                self.open(start, &format!("(?{kept}:"), Kind::Plain);
                self.flags = changed;
                Ok(())
            }
            _ => Err(self.error("missing -, : or )", self.at.min(self.pattern.len()))),
        }
    }
}
