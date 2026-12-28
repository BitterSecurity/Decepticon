//! Python `re` and `str` behaviour that Rust's own versions do not share.

use fancy_regex::{Regex, RegexBuilder};

/// Python's `\w` for `str` patterns; Rust's also takes marks and joiners.
const WORD: &str = r"\p{L}\p{N}_";
/// Python's `\s` also takes the ASCII separators.
const SPACE: &str = r"\s\x1c-\x1f";
/// Python folds these two to `i` when it ignores case; Rust does not.
const DOTTED_I: &str = "\u{130}\u{131}";

#[allow(dead_code)] // the model-call rules use it
/// Compiles a fixed Python pattern so that it matches the same text. A Python
/// search never gives up, so the backtracking limit is off.
pub(crate) fn regex(pattern: &str) -> Regex {
    builder(pattern)
        .backtrack_limit(usize::MAX)
        .build()
        .expect("valid pattern")
}

/// Compiles a Python pattern that an operator wrote. It keeps the backtracking
/// limit, so a search can fail but not hang.
pub(crate) fn try_regex(pattern: &str) -> fancy_regex::Result<Regex> {
    builder(pattern).build()
}

fn builder(pattern: &str) -> RegexBuilder {
    let (pattern, ignore_case) = match pattern.strip_prefix("(?i)") {
        Some(rest) => (rest, true),
        None => (pattern, false),
    };
    let mut builder = RegexBuilder::new(&translate(pattern, ignore_case));
    builder.case_insensitive(ignore_case);
    builder
}

/// Whether the pattern starts with global flags that make `$` match at each line.
fn is_multiline(pattern: &str) -> bool {
    let flags = pattern
        .strip_prefix("(?")
        .and_then(|rest| rest.split_once(')'));
    flags.is_some_and(|(flags, _)| {
        flags.contains('m') && flags.bytes().all(|flag| flag.is_ascii_lowercase())
    })
}

fn translate(pattern: &str, ignore_case: bool) -> String {
    let mut out = String::new();
    let mut class_start = None;
    let mut chars = pattern.chars();
    let multiline = is_multiline(pattern);
    while let Some(ch) = chars.next() {
        match (ch, class_start) {
            ('\\', _) => push_escape(&mut out, chars.next(), class_start.is_some()),
            ('[', None) => {
                class_start = Some(out.len());
                out.push('[');
            }
            (']', Some(start)) => {
                let class = &out[start + 1..];
                let at = start + 1 + usize::from(class.starts_with('^'));
                let has_i = ["a-z", "A-Z", "i", "I"].iter().any(|i| class.contains(i));
                if ignore_case && has_i {
                    out.insert_str(at, DOTTED_I);
                }
                out.push(']');
                class_start = None;
            }
            ('$', None) if !multiline => out.push_str(r"(?=\n?\z)"),
            ('i' | 'I', None) if ignore_case => out.push_str(&format!("[i{DOTTED_I}]")),
            _ => out.push(ch),
        }
    }
    out
}

fn push_escape(out: &mut String, escaped: Option<char>, in_class: bool) {
    match (escaped, in_class) {
        (Some('w'), true) => out.push_str(WORD),
        (Some('w'), false) => out.push_str(&format!("[{WORD}]")),
        (Some('s'), true) => out.push_str(SPACE),
        (Some('s'), false) => out.push_str(&format!("[{SPACE}]")),
        (Some('b'), false) => out.push_str(&format!(
            "(?:(?<=[{WORD}])(?![{WORD}])|(?<![{WORD}])(?=[{WORD}]))"
        )),
        (Some('Z'), false) => out.push_str(r"\z"),
        (Some(other), _) => {
            out.push('\\');
            out.push(other);
        }
        (None, _) => out.push('\\'),
    }
}
