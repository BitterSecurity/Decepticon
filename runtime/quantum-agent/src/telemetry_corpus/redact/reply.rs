//! Reads the model's answers. Anything but the exact agreed form is refused.

use std::sync::LazyLock;

use fancy_regex::Regex;
use quantum_agent_harness::prelude::Fail;

use super::{Identifier, invalid_reply};
use crate::python_object::codec::loads_unique;
use crate::python_object::{Dict, Py};
use crate::python_text::regex;
use crate::python_tool::strip;

/// The exception of a reply that breaks the contract.
pub(super) const INVALID: &str = "_InvalidReply";

const KINDS: [&str; 9] = [
    "ORG", "PERSON", "HOST", "IP", "URL", "DOMAIN", "CRED", "EMAIL", "PATH",
];

/// Parses a JSON answer, with or without a Markdown fence around it. JSON is
/// never picked out of other text, and no key may hide an earlier one.
pub(in crate::telemetry_corpus) fn parse_json(content: &str) -> Result<Py, Fail> {
    let mut text = strip(content);
    if let Some(fenced) = text.strip_prefix("```") {
        let fenced = fenced.trim_start_matches(|ch: char| ch.is_ascii_lowercase());
        text = strip_end(fenced.strip_prefix('\n').unwrap_or(fenced));
        if let Some(inner) = text.strip_suffix("```") {
            text = inner.strip_suffix('\n').unwrap_or(inner);
        }
    }
    loads_unique(text, INVALID)
}

/// Python `str.rstrip()`.
fn strip_end(text: &str) -> &str {
    text.trim_end_matches(|ch: char| ch.is_whitespace() || matches!(ch, '\u{1c}'..='\u{1f}'))
}

/// The members of an object that has exactly these keys.
fn members<'a, const N: usize>(value: &'a Py, keys: [&str; N]) -> Result<[&'a Py; N], Fail> {
    let Py::Dict(map) = value else {
        return Err(invalid_reply());
    };
    if map.len() != N || !keys.iter().all(|key| Dict::contains_key(map, *key)) {
        return Err(invalid_reply());
    }
    Ok(keys.map(|key| &map[key]))
}

pub(in crate::telemetry_corpus) fn redaction_identifiers(
    reply: &Py,
) -> Result<Vec<Identifier>, Fail> {
    let [Py::List(items)] = members(reply, ["identifiers"])? else {
        return Err(invalid_reply());
    };
    items.iter().map(identifier).collect()
}

fn identifier(item: &Py) -> Result<Identifier, Fail> {
    let [Py::Str(value), Py::Str(kind)] = members(item, ["value", "type"])? else {
        return Err(invalid_reply());
    };
    // Masking skips tiny fragments, so a report of one cannot be honoured.
    let tiny = strip(value).is_empty() || value.chars().count() < 3;
    if tiny || !KINDS.contains(&kind.as_str()) {
        return Err(invalid_reply());
    }
    Ok(Identifier {
        value: value.clone(),
        kind: kind.clone(),
    })
}

/// What the second pass says is the target.
#[derive(Debug, PartialEq)]
pub(in crate::telemetry_corpus) struct Target(String);

impl Target {
    /// A placeholder is no name, even when the model flags it.
    pub(super) fn is_masked(&self) -> bool {
        static NAME: LazyLock<Regex> = LazyLock::new(|| regex(r"\A<?[A-Z]+_\d+>?\z"));
        NAME.is_match(strip(&self.0)).unwrap_or(false)
    }
}

/// The named target, or nothing. A yes needs a name and a no must not have one.
pub(in crate::telemetry_corpus) fn verification_verdict(
    reply: &Py,
) -> Result<Option<Target>, Fail> {
    let [Py::Bool(identifying), Py::Str(entity), Py::Str(reason)] =
        members(reply, ["identifying", "entity", "reason"])?
    else {
        return Err(invalid_reply());
    };
    let unclean = |text: &str| text.contains(['\r', '\n', '"']);
    let named = !strip(entity).is_empty();
    if unclean(entity) || unclean(reason) || *identifying != named {
        return Err(invalid_reply());
    }
    Ok(identifying.then(|| Target(entity.clone())))
}
