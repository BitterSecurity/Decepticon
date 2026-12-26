//! Printable string extraction with a category for each string.

use std::sync::LazyLock;

use indexmap::IndexMap;
use quantum_agent_harness::prelude::Fail;
use regex::Regex;
use serde_json::{Value, json};

use crate::python_tool::python_error;

/// Python's `re` refuses a repetition count from here on.
const MAX_REPEAT: i64 = 4_294_967_295;
const DISPLAY_CHARS: usize = 256;
const KEY_LENGTHS: &[usize] = &[32, 40, 48, 56, 64, 96, 128];

const IMPORT_HINTS: &[&str] = &[
    "malloc",
    "free",
    "memcpy",
    "strcpy",
    "strcat",
    "printf",
    "sprintf",
    "fopen",
    "fread",
    "fwrite",
    "fork",
    "exec",
    "execve",
    "system",
    "socket",
    "bind",
    "listen",
    "accept",
    "connect",
    "recv",
    "send",
    "LoadLibraryA",
    "GetProcAddress",
    "VirtualAlloc",
    "VirtualProtect",
    "CreateThread",
    "CreateProcessA",
    "WinExec",
    "ShellExecuteA",
    "NtCreateThreadEx",
    "NtUnmapViewOfSection",
    "NtMapViewOfSection",
];

#[derive(Clone, Debug)]
pub(crate) struct ExtractedString {
    pub(crate) offset: usize,
    pub(crate) text: String,
    pub(crate) encoding: &'static str,
    pub(crate) category: &'static str,
}

impl ExtractedString {
    fn new(offset: usize, text: String, encoding: &'static str) -> Self {
        let category = classify(&text);
        Self {
            offset,
            text,
            encoding,
            category,
        }
    }

    pub(crate) fn to_json(&self) -> Value {
        let text: String = self.text.chars().take(DISPLAY_CHARS).collect();
        json!({
            "offset": format!("0x{:x}", self.offset),
            "text": text,
            "encoding": self.encoding,
            "category": self.category,
        })
    }
}

struct Patterns {
    url: Regex,
    ip: Regex,
    pem: Regex,
    hex_key: Regex,
    /// Categories tried in order once the ones above did not match.
    rest: [(&'static str, Regex); 5],
}

/// The text is printable ASCII, so these classes match what Python's do.
static PATTERNS: LazyLock<Patterns> = LazyLock::new(|| {
    let regex = |pattern| Regex::new(pattern).expect("valid built-in pattern");
    Patterns {
        url: regex(r#"(?i)\b(?:https?|ftp|ws)://[^\s<>"'`]+"#),
        ip: regex(r"\b(?:\d{1,3}\.){3}\d{1,3}\b"),
        pem: regex(r"-----BEGIN [A-Z ]+-----"),
        hex_key: regex(r"\b[0-9A-Fa-f]{32,}\b"),
        rest: [
            ("secret", regex(SECRET)),
            ("email", regex(r"\b[^@\s]+@[^@\s]+\.[^@\s]+\b")),
            (
                "path",
                regex(r"(?:/[A-Za-z0-9_.\-]+){2,}|[A-Z]:\\(?:[^\\\s]+\\)+[^\\\s]+"),
            ),
            (
                "format",
                regex(r"%[-+0# ]?(?:\d+)?(?:\.\d+)?[hljztL]?[dDiufFgGeEsScCpxXoabn]"),
            ),
            (
                "version",
                regex(r"\b\d+\.\d+(?:\.\d+)?(?:\.\d+)?(?:[-_][\w.+]+)?\b"),
            ),
        ],
    }
});

/// Stripe-style, AWS, Google, GitHub and Slack credentials, then JWTs.
const SECRET: &str = r"(?x)(?:
    sk[-_][A-Za-z0-9]{20,} |
    \bAKIA[0-9A-Z]{16}\b |
    \bAIza[0-9A-Za-z\-_]{35}\b |
    \bghp_[A-Za-z0-9]{36}\b |
    \bgho_[A-Za-z0-9]{36}\b |
    \bxox[baprs]-[A-Za-z0-9\-]{10,}\b |
    eyJ[A-Za-z0-9_\-]{10,}\.[A-Za-z0-9_\-]{10,}\.[A-Za-z0-9_\-]{10,}
)";

/// Only the first dotted quad and the first hex run in `text` are considered.
fn classify(text: &str) -> &'static str {
    let patterns = &*PATTERNS;
    if patterns.url.is_match(text) {
        return "url";
    }
    let is_ip = |quad: &str| quad.split('.').all(|part| part.parse::<u8>().is_ok());
    if patterns
        .ip
        .find(text)
        .is_some_and(|quad| is_ip(quad.as_str()))
    {
        return "ip";
    }
    if patterns.pem.is_match(text)
        || patterns
            .hex_key
            .find(text)
            .is_some_and(|key| KEY_LENGTHS.contains(&key.len()))
    {
        return "crypto";
    }
    for (category, pattern) in &patterns.rest {
        if pattern.is_match(text) {
            return category;
        }
    }
    if IMPORT_HINTS.iter().any(|hint| text.contains(hint)) {
        return "import";
    }
    "text"
}

fn printable(byte: Option<&u8>) -> bool {
    byte.is_some_and(|byte| matches!(byte, 0x20..=0x7e))
}

/// Runs of at least `min_length` printable characters, each `width` bytes wide
/// with zero padding.
fn runs(blob: &[u8], min_length: usize, width: usize) -> Vec<(usize, String)> {
    let at_character =
        |at: usize| printable(blob.get(at)) && (width == 1 || blob.get(at + 1) == Some(&0));
    let mut found = Vec::new();
    let mut start = 0;
    while start < blob.len() {
        let mut end = start;
        while at_character(end) {
            end += width;
        }
        if end > start && (end - start) / width >= min_length {
            let bytes = blob[start..end].iter().step_by(width);
            found.push((start, bytes.map(|byte| char::from(*byte)).collect()));
        }
        start = end.max(start + 1);
    }
    found
}

/// Printable ASCII strings, then UTF-16LE ones, in file order.
pub(crate) fn extract_strings(blob: &[u8], min_length: i64) -> Result<Vec<ExtractedString>, Fail> {
    if min_length >= MAX_REPEAT {
        return Err(python_error(
            "OverflowError",
            "the repetition number is too large",
        ));
    }
    let min_length = usize::try_from(min_length).unwrap_or(0).max(2);
    let mut strings = Vec::new();
    for (width, encoding) in [(1, "ascii"), (2, "utf16le")] {
        for (offset, text) in runs(blob, min_length, width) {
            strings.push(ExtractedString::new(offset, text, encoding));
        }
    }
    Ok(strings)
}

/// Groups strings by category, both in order of first appearance.
pub(crate) fn group_by_category(
    strings: Vec<ExtractedString>,
) -> IndexMap<&'static str, Vec<ExtractedString>> {
    let mut groups: IndexMap<_, Vec<_>> = IndexMap::new();
    for string in strings {
        groups.entry(string.category).or_default().push(string);
    }
    groups
}
