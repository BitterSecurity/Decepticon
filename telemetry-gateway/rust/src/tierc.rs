//! Looks for addresses, hosts and credentials in the text of a batch.
//!
//! The client masks them before it sends. This is the second line of defence:
//! one match refuses the whole batch. A match is never returned or logged,
//! because that would leak it. Refusing a clean batch is far cheaper than
//! forwarding the address of a target, so the patterns are broad.

use std::sync::LazyLock;

use regex::Regex;

use crate::json::Json;
use crate::schema::{Fields, pattern, units};

/// Class and pattern, with the most specific class first.
///
/// They find what the JavaScript patterns of the client's masker find. Word
/// boundaries and cases are ASCII only, `SPACE` is the white space of JavaScript,
/// and a neighbour that must be absent is written as one that must be another
/// character, because these patterns run in linear time and cannot look around.
const PATTERNS: [(&str, &str); 11] = [
    ("private_key", r"-----BEGIN (?:[A-Z ]+ )?PRIVATE KEY-----"),
    (
        "jwt",
        r"(?-u:\b)eyJ[A-Za-z0-9_-]{6,}\.[A-Za-z0-9_-]{6,}\.[A-Za-z0-9_-]{6,}(?-u:\b)",
    ),
    (
        "aws_access_key",
        r"(?-u:\b)(?:AKIA|ASIA)[0-9A-Z]{16}(?-u:\b)",
    ),
    (
        "email",
        r"(?-u:\b)[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}(?-u:\b)",
    ),
    ("url", r"(?-u:\b)[Hh][Tt][Tt][Pp][Ss]?://[^SPACE/$.?#]"),
    // A digit may follow a letter directly, as in `ESXI10.10.0.95`, so a word
    // boundary is not enough here.
    (
        "ipv4",
        r"(?:^|[^0-9.])(?:(?:25[0-5]|2[0-4][0-9]|1?[0-9]?[0-9])\.){3}(?:25[0-5]|2[0-4][0-9]|1?[0-9]?[0-9])(?:[^0-9.]|$)",
    ),
    // Four groups at least, because three are a time of day.
    (
        "ipv6",
        r"(?-u:\b)(?:[A-Fa-f0-9]{1,4}:){3,7}[A-Fa-f0-9]{1,4}(?-u:\b)|(?-u:\b)(?:[A-Fa-f0-9]{1,4}:){1,7}:(?-u:\b)",
    ),
    (
        "mac",
        r"(?-u:\b)(?:[0-9A-Fa-f]{2}:){5}[0-9A-Fa-f]{2}(?-u:\b)",
    ),
    (
        "user_pass",
        r"(?-u:\b)[A-Za-z0-9_.-]+:[^SPACE:@/]{4,}@[A-Za-z0-9_.-]+",
    ),
    // Secret material in base64 or hexadecimal.
    ("opaque_blob", r"(?-u:\b)[A-Za-z0-9+/]{40,}={0,2}(?-u:\b)"),
    // The last label has letters only, so versions do not match. A `(` after it
    // means a function call such as `json.load(`. The client masks by the same
    // rule, so everything refused here can be masked there.
    (
        "domain",
        r"(?-u:\b)(?:[A-Za-z0-9](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?\.)+[A-Za-z]{2,}(?-u:\b)(?:[^(]|$)",
    ),
];

const SPACE: &str =
    r"\t-\r \u{a0}\u{1680}\u{2000}-\u{200a}\u{2028}\u{2029}\u{202f}\u{205f}\u{3000}\u{feff}";

static COMPILED: LazyLock<Vec<(&str, Regex)>> = LazyLock::new(|| {
    let patterns = PATTERNS.iter();
    patterns
        .map(|(class, source)| (*class, pattern(&source.replace("SPACE", SPACE))))
        .collect()
});

/// Fields whose dotted values are fixed by the schema and look like hosts.
const FIXED: [&str; 2] = ["type", "event_type"];

/// Where something forbidden was found, and its class.
#[derive(Debug, PartialEq)]
pub struct Hit {
    pub class: &'static str,
    pub path: String,
}

/// The first class that `text` contains.
pub fn scan_text(text: &[u16]) -> Option<&'static str> {
    let text = units(text);
    let mut patterns = COMPILED.iter();
    let found = patterns.find(|(_, pattern)| pattern.is_match(&text));
    found.map(|(class, _)| *class)
}

fn scan_value(value: &Json, path: String) -> Option<Hit> {
    match value {
        Json::Text(text) => scan_text(text).map(|class| Hit { class, path }),
        Json::List(items) => {
            let mut items = items.iter().enumerate();
            items.find_map(|(index, item)| scan_value(item, format!("{path}[{index}]")))
        }
        _ => None,
    }
}

/// Scans every text of the events.
pub fn scan(events: &[Fields]) -> Option<Hit> {
    events.iter().enumerate().find_map(|(index, event)| {
        let mut fields = event.iter().filter(|(name, _)| !FIXED.contains(name));
        fields.find_map(|(name, value)| scan_value(value, format!("$.events[{index}].{name}")))
    })
}
