//! Python string, regular expression and file behaviour that ported tools show
//! in their results.

use std::io;

use fancy_regex::{Regex, RegexBuilder};
use quantum_agent_harness::prelude::Fail;

use crate::python_json::str_repr;
use crate::python_tool::{error_json, python_error};

/// Compiles a Python `str` pattern.
///
/// Python's `\w` has no combining marks, its `\s` includes 0x1c to 0x1f, and
/// its `$` also matches before a final newline. A Python search never gives up,
/// so the backtracking limit is off.
pub(crate) fn python_regex(pattern: &str) -> Regex {
    const WORD: &str = r"\p{L}\p{N}_";
    const SPACE: &str = r"\s\x1c-\x1f";
    let boundary = format!("(?:(?<=[{WORD}])(?![{WORD}])|(?<![{WORD}])(?=[{WORD}]))");
    let mut out = String::new();
    let mut in_class = false;
    let mut chars = pattern.chars();
    while let Some(ch) = chars.next() {
        match (ch, in_class) {
            ('\\', _) => match (chars.next(), in_class) {
                (Some('w'), true) => out.push_str(WORD),
                (Some('w'), false) => out.push_str(&format!("[{WORD}]")),
                (Some('s'), true) => out.push_str(SPACE),
                (Some('s'), false) => out.push_str(&format!("[{SPACE}]")),
                (Some('b'), false) => out.push_str(&boundary),
                (next, _) => {
                    out.push('\\');
                    out.extend(next);
                }
            },
            ('$', false) => out.push_str(r"(?=\n?\z)"),
            _ => {
                in_class = match ch {
                    '[' => true,
                    ']' => false,
                    _ => in_class,
                };
                out.push(ch);
            }
        }
    }
    RegexBuilder::new(&out)
        .backtrack_limit(usize::MAX)
        .build()
        .expect("valid built-in pattern")
}

/// A search failure, which the unlimited patterns above should never give.
pub(crate) fn regex_error(error: fancy_regex::Error) -> Fail {
    python_error("RuntimeError", format!("pattern search failed: {error}"))
}

/// Python `str.splitlines()`.
pub(crate) fn splitlines(text: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut start = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((at, ch)) = chars.next() {
        if !matches!(
            ch,
            '\n' | '\r' | '\u{b}' | '\u{c}' | '\u{1c}'
                ..='\u{1e}' | '\u{85}' | '\u{2028}' | '\u{2029}'
        ) {
            continue;
        }
        lines.push(&text[start..at]);
        if ch == '\r' {
            chars.next_if(|(_, next)| *next == '\n');
        }
        start = chars.peek().map_or(text.len(), |(next, _)| *next);
    }
    if start < text.len() {
        lines.push(&text[start..]);
    }
    lines
}

/// Python universal newlines: `\r\n` and `\r` read as `\n`.
pub(crate) fn universal_newlines(text: String) -> String {
    if text.contains('\r') {
        text.replace("\r\n", "\n").replace('\r', "\n")
    } else {
        text
    }
}

/// Python `str(pathlib.Path(path))` on a POSIX host.
pub(crate) fn path_text(path: &str) -> String {
    let root = match path.bytes().take_while(|byte| *byte == b'/').count() {
        0 => "",
        2 => "//",
        _ => "/",
    };
    let parts: Vec<_> = path
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .collect();
    let text = format!("{root}{}", parts.join("/"));
    if text.is_empty() { ".".into() } else { text }
}

/// How reading a file failed.
#[derive(Debug)]
pub(crate) enum ReadError {
    /// `OSError`, with its `str()`.
    Os(String),
    /// Any other exception.
    Other(Fail),
}

impl ReadError {
    pub(crate) fn new(error: &io::Error, path: &str) -> Self {
        let Some(code) = error.raw_os_error() else {
            return Self::Other(python_error("ValueError", "embedded null byte"));
        };
        let text = error.to_string();
        let reason = text
            .strip_suffix(&format!(" (os error {code})"))
            .unwrap_or(&text);
        Self::Os(format!("[Errno {code}] {reason}: {}", str_repr(path)))
    }

    /// The reply of a tool that catches only `OSError`.
    pub(crate) fn reply(self) -> Result<String, Fail> {
        match self {
            Self::Os(message) => Ok(error_json(message)),
            Self::Other(fail) => Err(fail),
        }
    }
}

/// Python `Path(path).read_bytes()`.
pub(crate) fn read_bytes(path: &str) -> Result<Vec<u8>, ReadError> {
    let path = path_text(path);
    std::fs::read(&path).map_err(|error| ReadError::new(&error, &path))
}

pub(crate) fn decode_utf8(bytes: Vec<u8>) -> Result<String, Fail> {
    String::from_utf8(bytes).map_err(|error| python_error("UnicodeDecodeError", error.to_string()))
}

/// Python `Path(path).read_text(encoding="utf-8")`.
pub(crate) fn read_text(path: &str) -> Result<String, ReadError> {
    let text = decode_utf8(read_bytes(path)?).map_err(ReadError::Other)?;
    Ok(universal_newlines(text))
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
        let cases: Vec<Value> = serde_json::from_str(recorded).unwrap();
        assert!(!cases.is_empty());
        for case in cases {
            let directory = tempfile::tempdir().unwrap();
            let workspace = directory.path().to_str().unwrap();
            write_files(&case, directory.path());
            let args = in_workspace(&case["args"], workspace);
            let reply = call(case["tool"].as_str().unwrap(), args.as_object().unwrap());
            assert_reply(&case, workspace, reply);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[test]
    fn text_helpers_match_recorded_python_results() {
        let recorded: Value =
            serde_json::from_str(include_str!("../fixtures/parity-units/text.json")).unwrap();
        for case in recorded["splitlines"].as_array().unwrap() {
            let input = case["input"].as_str().unwrap();
            assert_eq!(
                serde_json::json!(splitlines(input)),
                case["lines"],
                "{input:?}"
            );
        }
        for case in recorded["paths"].as_array().unwrap() {
            let input = case["input"].as_str().unwrap();
            assert_eq!(path_text(input), case["path"], "{input:?}");
        }
        for case in recorded["patterns"].as_array().unwrap() {
            let (pattern, input) = (
                case["pattern"].as_str().unwrap(),
                case["input"].as_str().unwrap(),
            );
            let found: Vec<_> = python_regex(pattern)
                .find_iter(input)
                .map(|found| found.unwrap().as_str().to_owned())
                .collect();
            assert_eq!(
                serde_json::json!(found),
                case["found"],
                "{pattern} {input:?}"
            );
        }
    }
}
