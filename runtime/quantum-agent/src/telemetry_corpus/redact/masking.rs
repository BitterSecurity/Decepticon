//! Cuts trajectories into windows and replaces what the model reported. The
//! model only names values; it never rewrites the text.

use std::collections::HashMap;
use std::sync::LazyLock;

use fancy_regex::Regex;
use quantum_agent_harness::prelude::Fail;

use crate::python_object::{Py, or_default};
use crate::python_text::{prefix, regex, regex_error};
use crate::python_tool::python_error;
use crate::telemetry_corpus::decimal_digit;

/// The fields of a step with free text; all others are short names or numbers.
const TEXT_FIELDS: [&str; 3] = ["text", "args_text", "observation"];
const PLACEHOLDER: &str = r"<([A-Z]+)_(\d+)>";
const MAX_INT_DIGITS: usize = 4300;

#[derive(Clone, Debug, PartialEq)]
pub(in crate::telemetry_corpus) struct Identifier {
    pub(in crate::telemetry_corpus) value: String,
    pub(in crate::telemetry_corpus) kind: String,
}

pub(super) fn is_placeholder(value: &str) -> bool {
    static WHOLE: LazyLock<Regex> = LazyLock::new(|| regex(&format!(r"\A{PLACEHOLDER}\z")));
    WHOLE.is_match(value).unwrap_or(false)
}

/// Whether a text field of any step holds `value`.
pub(super) fn occurs(steps: &[Py], value: &str) -> bool {
    steps.iter().any(|step| {
        TEXT_FIELDS.iter().any(|field| match step {
            Py::Dict(step) => step
                .get(*field)
                .and_then(Py::as_str)
                .is_some_and(|text| text.contains(value)),
            _ => false,
        })
    })
}

/// `str(step.get(field) or "")`
fn field_text(step: &Py, field: &str) -> Result<String, Fail> {
    Ok(or_default(step.get(field)?, "".into()).text())
}

/// Cuts the free text of all steps into windows of at most `size` characters,
/// not counting the line breaks between fields. Nothing is left out.
pub(in crate::telemetry_corpus) fn text_windows(
    steps: &[Py],
    size: usize,
) -> Result<Vec<String>, Fail> {
    let mut windows = Vec::new();
    let mut parts: Vec<String> = Vec::new();
    let mut used = 0;
    for step in steps {
        for field in TEXT_FIELDS {
            let text = field_text(step, field)?;
            let mut rest = text.as_str();
            while !rest.is_empty() {
                if used >= size {
                    windows.push(parts.join("\n"));
                    parts.clear();
                    used = 0;
                }
                let head = prefix(rest, size - used);
                used += head.chars().count();
                parts.push(head.to_owned());
                rest = &rest[head.len()..];
            }
        }
    }
    if !parts.is_empty() {
        windows.push(parts.join("\n"));
    }
    Ok(windows)
}

/// Replaces the identifiers in every text field and counts the fields that
/// changed for each. Longer values go first, so that none is cut by a shorter
/// one, and numbers go on after the placeholders already in the text.
pub(in crate::telemetry_corpus) fn apply_identifiers(
    steps: &[Py],
    identifiers: &[Identifier],
) -> Result<(Vec<Py>, usize), Fail> {
    let tokens = tokens(highest_numbers(steps)?, identifiers);
    let mut applied = 0;
    let mut out = steps.to_vec();
    for step in &mut out {
        for field in TEXT_FIELDS {
            let Some(text) = step.get(field)?.filter(|text| text.truthy()) else {
                continue;
            };
            let mut text = text.clone();
            for (value, token) in &tokens {
                if text.contains(value)? {
                    text = text.str_method("replace")?.replace(value, token).into();
                    applied += 1;
                }
            }
            if let Py::Dict(step) = step {
                step.insert(field.into(), text);
            }
        }
    }
    Ok((out, applied))
}

/// The highest number of each kind of placeholder in the text.
fn highest_numbers(steps: &[Py]) -> Result<HashMap<String, Count>, Fail> {
    static ANY: LazyLock<Regex> = LazyLock::new(|| regex(PLACEHOLDER));
    let mut highest: HashMap<String, Count> = HashMap::new();
    for step in steps {
        for field in TEXT_FIELDS {
            for found in ANY.captures_iter(&field_text(step, field)?) {
                let found = found.map_err(regex_error)?;
                let group = |index| found.get(index).map_or("", |group| group.as_str());
                let number = Count::parse(group(2))?;
                let known = highest.entry(group(1).to_owned()).or_default();
                *known = number.max(std::mem::take(known));
            }
        }
    }
    Ok(highest)
}

fn tokens(mut numbers: HashMap<String, Count>, identifiers: &[Identifier]) -> Vec<(&str, String)> {
    let mut longest_first: Vec<&Identifier> = identifiers.iter().collect();
    longest_first.sort_by_key(|item| std::cmp::Reverse(item.value.chars().count()));
    let mut tokens: Vec<(&str, String)> = Vec::new();
    for Identifier { value, kind } in longest_first {
        let known = tokens.iter().any(|(known, _)| known == value);
        if value.chars().count() < 3 || is_placeholder(value) || known {
            continue;
        }
        let number = numbers.entry(kind.clone()).or_default();
        number.increment();
        tokens.push((value, format!("<{kind}_{}>", number.text())));
    }
    tokens
}

/// A number of any size, as Python counts: digits, the last one first.
#[derive(Clone, Default)]
struct Count(Vec<u32>);

impl Count {
    fn parse(text: &str) -> Result<Self, Fail> {
        if text.chars().count() > MAX_INT_DIGITS {
            return Err(python_error("ValueError", "Exceeds the limit for integers"));
        }
        let mut digits: Vec<u32> = text.chars().rev().filter_map(decimal_digit).collect();
        while digits.last() == Some(&0) {
            digits.pop();
        }
        Ok(Self(digits))
    }

    fn max(self, other: Self) -> Self {
        let order = |count: &Self| (count.0.len(), count.0.iter().rev().copied().collect());
        let (left, right): ((usize, Vec<u32>), _) = (order(&self), order(&other));
        if left > right { self } else { other }
    }

    fn increment(&mut self) {
        for digit in &mut self.0 {
            if *digit < 9 {
                *digit += 1;
                return;
            }
            *digit = 0;
        }
        self.0.push(1);
    }

    fn text(&self) -> String {
        self.0.iter().rev().map(u32::to_string).collect()
    }
}
