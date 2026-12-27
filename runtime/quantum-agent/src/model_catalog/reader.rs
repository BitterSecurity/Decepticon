//! Reads JSON documents and reports every mistake under the paths, types and
//! messages of Pydantic.

use std::fmt;

use serde_json::{Map, Value};

/// Everything wrong with one document.
#[derive(Debug, PartialEq)]
pub(super) struct Invalid {
    title: &'static str,
    issues: Vec<Issue>,
}

#[derive(Debug, PartialEq)]
pub(super) struct Issue {
    path: String,
    kind: &'static str,
    message: String,
}

impl Invalid {
    /// Each issue as `[path, type, message]`.
    #[cfg(test)]
    pub(super) fn listed(&self) -> Value {
        let issues = self.issues.iter();
        issues
            .map(|issue| serde_json::json!([issue.path, issue.kind, issue.message]))
            .collect()
    }
}

impl fmt::Display for Invalid {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let count = self.issues.len();
        let plural = if count == 1 { "" } else { "s" };
        write!(
            formatter,
            "{count} validation error{plural} for {}",
            self.title
        )?;
        for issue in &self.issues {
            if !issue.path.is_empty() {
                write!(formatter, "\n{}", issue.path)?;
            }
            write!(formatter, "\n  {} [type={}]", issue.message, issue.kind)?;
        }
        Ok(())
    }
}

/// One JSON value of a document, where it stands and the issues found so far.
pub(super) struct Reader<'a> {
    pub(super) value: &'a Value,
    path: String,
}

pub(super) type Issues = Vec<Issue>;

impl<'a> Reader<'a> {
    pub(super) fn at(&self, name: impl fmt::Display, value: &'a Value) -> Self {
        let path = if self.path.is_empty() {
            name.to_string()
        } else {
            format!("{}.{name}", self.path)
        };
        Self { value, path }
    }

    pub(super) fn issue(
        &self,
        issues: &mut Issues,
        kind: &'static str,
        message: impl Into<String>,
    ) {
        issues.push(Issue {
            path: self.path.clone(),
            kind,
            message: message.into(),
        });
    }

    pub(super) fn map(&self, issues: &mut Issues) -> Option<&'a Map<String, Value>> {
        let map = self.value.as_object();
        if map.is_none() {
            self.issue(issues, "dict_type", "Input should be an object");
        }
        map
    }

    pub(super) fn document(&self, issues: &mut Issues) -> Option<&'a Map<String, Value>> {
        let map = self.value.as_object();
        if map.is_none() {
            self.issue(issues, "model_type", "Input should be an object");
        }
        map
    }

    pub(super) fn list(&self, issues: &mut Issues) -> Option<Vec<Self>> {
        let Some(items) = self.value.as_array() else {
            self.issue(issues, "list_type", "Input should be a valid array");
            return None;
        };
        let items = items.iter().enumerate();
        Some(items.map(|(index, item)| self.at(index, item)).collect())
    }

    pub(super) fn text(&self, issues: &mut Issues) -> Option<String> {
        let text = self.value.as_str().map(str::to_owned);
        if text.is_none() {
            self.issue(issues, "string_type", "Input should be a valid string");
        }
        text
    }

    pub(super) fn texts(&self, issues: &mut Issues) -> Option<Vec<String>> {
        let items = self.list(issues)?;
        let texts: Vec<_> = items.iter().map(|item| item.text(issues)).collect();
        texts.into_iter().collect()
    }

    pub(super) fn one_of(
        &self,
        issues: &mut Issues,
        choices: &[&'static str],
    ) -> Option<&'static str> {
        let found = choices
            .iter()
            .find(|choice| self.value.as_str() == Some(choice));
        if found.is_none() {
            let quoted: Vec<_> = choices.iter().map(|choice| format!("'{choice}'")).collect();
            let expected = match quoted.split_last() {
                Some((last, rest)) if !rest.is_empty() => format!("{} or {last}", rest.join(", ")),
                _ => quoted.concat(),
            };
            let message = format!("Input should be {expected}");
            self.issue(issues, "literal_error", message);
        }
        found.copied()
    }

    pub(super) fn hex(&self, issues: &mut Issues, length: usize) -> Option<String> {
        let text = self.text(issues)?;
        let valid = text.len() == length
            && text
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
        if !valid {
            let message = format!("String should match pattern '^[0-9a-f]{{{length}}}$'");
            self.issue(issues, "string_pattern_mismatch", message);
        }
        valid.then_some(text)
    }

    /// The member `name`, which must be present.
    pub(super) fn required(&self, issues: &mut Issues, name: &str) -> Option<Self> {
        match self.value.get(name) {
            Some(value) => Some(self.at(name, value)),
            None => {
                self.at(name, self.value)
                    .issue(issues, "missing", "Field required");
                None
            }
        }
    }

    /// The member `name` unless it is absent or null.
    pub(super) fn nullable(&self, name: &str) -> Option<Self> {
        let value = self.value.get(name).filter(|value| !value.is_null())?;
        Some(self.at(name, value))
    }

    pub(super) fn no_others(
        &self,
        issues: &mut Issues,
        map: &'a Map<String, Value>,
        known: &[&str],
    ) {
        for (name, value) in map {
            if !known.contains(&name.as_str()) {
                let message = "Extra inputs are not permitted";
                self.at(name, value)
                    .issue(issues, "extra_forbidden", message);
            }
        }
    }

    pub(super) fn require(&self, issues: &mut Issues, check: Result<(), &str>) -> Option<()> {
        if let Err(detail) = check {
            self.issue(issues, "value_error", format!("Value error, {detail}"));
        }
        check.ok()
    }
}

/// Reads `value` with `read` and fails when any issue was found.
pub(super) fn validate<T>(
    title: &'static str,
    value: &Value,
    read: impl FnOnce(&Reader<'_>, &mut Issues) -> Option<T>,
) -> Result<T, Invalid> {
    let mut issues = Vec::new();
    let reader = Reader {
        value,
        path: String::new(),
    };
    match read(&reader, &mut issues) {
        Some(document) if issues.is_empty() => Ok(document),
        _ => Err(Invalid { title, issues }),
    }
}

/// Reads a document's members, or nothing when any of them has an issue.
macro_rules! members {
    ($reader:expr, $issues:expr, [$($known:literal),+], $body:expr) => {{
        let map = $reader.document($issues)?;
        let before = $issues.len();
        let members = $body;
        $reader.no_others($issues, map, &[$($known),+]);
        if $issues.len() > before {
            return None;
        }
        members
    }};
}
pub(super) use members;
