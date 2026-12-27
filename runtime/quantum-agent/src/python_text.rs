//! Python `re` and `str` behaviour that Rust's own versions do not share.

use fancy_regex::{Captures, Regex, RegexBuilder};
use quantum_agent_harness::prelude::Fail;

use crate::python_tool::python_error;

/// Python's `\w` for `str` patterns; Rust's also takes marks and joiners.
const WORD: &str = r"\p{L}\p{N}_";
/// Python's `\s` also takes the ASCII separators.
const SPACE: &str = r"\s\x1c-\x1f";
/// Python folds these two to `i` when it ignores case; Rust does not.
const DOTTED_I: &str = "\u{130}\u{131}";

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

/// Python `pattern.search(text)`.
pub(crate) fn search<'t>(
    pattern: &Regex,
    text: &'t str,
) -> Result<Option<Captures<'t, str>>, Fail> {
    pattern.captures(text).map_err(regex_error)
}

pub(crate) fn regex_error(error: fancy_regex::Error) -> Fail {
    python_error("RuntimeError", format!("pattern search failed: {error}"))
}

/// Python `str.splitlines()`.
pub(crate) fn splitlines(text: &str) -> Vec<&str> {
    let is_break = |ch: char| {
        matches!(
            ch,
            '\n' | '\r' | '\u{b}' | '\u{c}' | '\u{1c}'
                ..='\u{1e}' | '\u{85}' | '\u{2028}' | '\u{2029}'
        )
    };
    let mut lines = Vec::new();
    let mut rest = text;
    while let Some(end) = rest.find(is_break) {
        lines.push(&rest[..end]);
        let after = &rest[end..];
        rest = after.strip_prefix("\r\n").unwrap_or_else(|| {
            let mut chars = after.chars();
            chars.next();
            chars.as_str()
        });
    }
    if !rest.is_empty() {
        lines.push(rest);
    }
    lines
}

/// Python `text[:limit]`.
pub(crate) fn prefix(text: &str, limit: usize) -> &str {
    text.char_indices()
        .nth(limit)
        .map_or(text, |(end, _)| &text[..end])
}

#[cfg(test)]
pub(crate) mod parity {
    //! Compares whole reply texts, so key order and number forms count too.

    use super::*;
    use base64::{Engine, engine::general_purpose::STANDARD};
    use serde_json::{Map, Value, json};

    /// Replaces `<workspace>` in recorded text with the case's directory.
    pub(crate) fn in_workspace(value: &Value, workspace: &str) -> Value {
        match value {
            Value::String(text) => json!(text.replace("<workspace>", workspace)),
            Value::Array(items) => items
                .iter()
                .map(|item| in_workspace(item, workspace))
                .collect(),
            Value::Object(map) => map
                .iter()
                .map(|(key, item)| (key.clone(), in_workspace(item, workspace)))
                .collect::<Map<_, _>>()
                .into(),
            other => other.clone(),
        }
    }

    pub(crate) fn write_files(case: &Value, root: &std::path::Path) {
        for (name, content) in case["files"].as_object().into_iter().flatten() {
            let bytes = STANDARD.decode(content.as_str().unwrap()).unwrap();
            std::fs::write(root.join(name), bytes).unwrap();
        }
    }

    pub(crate) fn assert_reply(case: &Value, workspace: &str, reply: Result<String, Fail>) {
        let label = format!("{}: {}", case["tool"], case["name"]);
        match reply {
            Ok(text) => {
                let expected = case["reply"].as_str().unwrap_or_else(|| {
                    panic!("{label}: Python raised {}, got {text}", case["raises"])
                });
                assert_eq!(text.replace(workspace, "<workspace>"), expected, "{label}");
            }
            Err(Fail::Py(kind, message)) => {
                assert_eq!(case["raises"], kind, "{label}: {message}");
                if let Some(expected) = case["message"].as_str() {
                    assert_eq!(message, expected, "{label}");
                }
            }
            Err(other) => panic!("{label}: {other:?}"),
        }
    }

    pub(crate) fn assert_replies(
        recorded: &str,
        call: impl Fn(&str, &Map<String, Value>) -> Result<String, Fail>,
    ) {
        let recorded = crate::python_tool::parity::read_fixture(recorded);
        let cases = recorded.as_array().unwrap();
        assert!(!cases.is_empty());
        for case in cases {
            let directory = tempfile::tempdir().unwrap();
            let workspace = directory.path().to_str().unwrap();
            write_files(case, directory.path());
            let args = in_workspace(&case["args"], workspace);
            let reply = call(case["tool"].as_str().unwrap(), args.as_object().unwrap());
            assert_reply(case, workspace, reply);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::research::recon_replay::each_unit;
    use serde_json::{Value, json};

    const RECON: &str = include_str!("../fixtures/parity-units/recon_text.json");

    #[test]
    fn text_helpers_match_recorded_python_results() {
        let recorded: Value =
            serde_json::from_str(include_str!("../fixtures/parity-units/text.json")).unwrap();
        for case in recorded["splitlines"].as_array().unwrap() {
            let input = case["input"].as_str().unwrap();
            assert_eq!(json!(splitlines(input)), case["lines"], "{input:?}");
        }
        for case in recorded["patterns"].as_array().unwrap() {
            let (pattern, input) = (
                case["pattern"].as_str().unwrap(),
                case["input"].as_str().unwrap(),
            );
            let found: Vec<_> = regex(pattern)
                .find_iter(input)
                .map(|found| found.unwrap().as_str().to_owned())
                .collect();
            assert_eq!(json!(found), case["found"], "{pattern} {input:?}");
        }
    }

    #[test]
    fn searches_match_recorded_python_calls() {
        each_unit(RECON, "search", |args, expected| {
            let (pattern, text) = (args[0].as_str().unwrap(), args[1].as_str().unwrap());
            let compiled = regex(pattern);
            let found = search(&compiled, text).unwrap().map(|captures| {
                let found = captures.get(0).unwrap();
                let chars = |end: usize| text[..end].chars().count();
                [chars(found.start()), chars(found.end())]
            });
            assert_eq!(json!(found), *expected, "{pattern} on {text:?}");
        });
    }

    #[test]
    fn lines_match_recorded_python_calls() {
        each_unit(RECON, "split_lines", |args, expected| {
            assert_eq!(json!(splitlines(args[0].as_str().unwrap())), *expected);
        });
    }
}
