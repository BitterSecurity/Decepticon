//! Machine rules of engagement: the one evaluator for targets, commands and
//! testing windows, as in Python's `decepticon_core.types.roe`.
//!
//! Absent state is never read as configured state. Without a valid
//! `machine_enforcement` block every check refuses, and a target also needs a
//! non-empty `in_scope` list. Explicit denials come before that list.

mod rule;
mod windows;

use std::io::ErrorKind;
use std::path::Path;

use serde_json::{Map, Value};

use crate::python_text::try_regex;
use crate::python_tool::strip;
use crate::python_value::python_repr_str;

pub(crate) use rule::parse_address;
pub(crate) use rule::parse_network;
pub use rule::{ScopeRule, matches_domain_glob, wildcard_base_domain};
pub use windows::{Windows, isoformat};

const METADATA_HOSTS: [&str; 5] = [
    "169.254.169.254",
    "fd00:ec2::254",
    "metadata.google.internal",
    "metadata.azure.com",
    "100.100.100.200",
];
const UNCONFIGURED: &str = "machine RoE is not configured (missing, malformed, or empty plan/roe.json:machine_enforcement); refusing (fail-closed). Provision an engagement RoE with at least one in_scope target.";
const EMPTY_SCOPE: &str = "machine RoE has an empty in_scope allowlist; refusing target egress (fail-closed). Add at least one authorized in_scope target to plan/roe.json.";

/// The outcome of one check.
#[derive(Clone, Debug, PartialEq)]
pub struct Decision {
    pub allow: bool,
    pub code: &'static str,
    pub detail: String,
    pub risk: &'static str,
    pub matched: Vec<String>,
}

impl Decision {
    fn allow(code: &'static str, detail: String) -> Self {
        Self {
            allow: true,
            code,
            detail,
            risk: "low",
            matched: Vec::new(),
        }
    }

    pub(crate) fn refuse(code: &'static str, detail: impl Into<String>) -> Self {
        Self {
            allow: false,
            code,
            detail: detail.into(),
            risk: "high",
            matched: Vec::new(),
        }
    }

    pub(crate) fn unconfigured() -> Self {
        Self::refuse("ROE_CONFIG_MISSING", UNCONFIGURED)
    }

    fn matching(mut self, entry: &str) -> Self {
        self.matched.push(entry.into());
        self
    }

    fn risk(mut self, risk: &'static str) -> Self {
        self.risk = risk;
        self
    }
}

/// The rules of one engagement. The default value is unconfigured.
#[derive(Clone, Debug, Default)]
pub struct MachineEnforcement {
    configured: bool,
    in_scope: Vec<ScopeRule>,
    out_of_scope: Vec<ScopeRule>,
    forbidden_destinations: Vec<String>,
    forbidden_commands: Vec<String>,
    allow_cloud_metadata: bool,
    allow_sensitive_tlds: bool,
    pub windows: Windows,
}

/// What a `roe.json` file holds.
pub enum RoeFile {
    /// There is no file, or it has no `machine_enforcement`.
    Absent,
    /// The file or its block cannot be read, so its restrictions are unknown.
    Malformed,
    Rules(MachineEnforcement),
}

impl RoeFile {
    pub fn read(path: &Path) -> Self {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(error)
                if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) =>
            {
                return Self::Absent;
            }
            Err(_) => return Self::Malformed,
        };
        let Ok(document) = serde_json::from_str::<Value>(&text) else {
            return Self::Malformed;
        };
        match document.get("machine_enforcement") {
            None | Some(Value::Null) => Self::Absent,
            Some(Value::Object(block)) => {
                MachineEnforcement::from_block(block).map_or(Self::Malformed, Self::Rules)
            }
            Some(_) => Self::Malformed,
        }
    }

    /// The rules to check against. Anything but valid rules refuses.
    pub fn enforcement(self) -> MachineEnforcement {
        match self {
            Self::Rules(rules) => rules,
            Self::Absent | Self::Malformed => MachineEnforcement::default(),
        }
    }
}

impl MachineEnforcement {
    /// Parses a whole `plan/roe.json` document. A missing or malformed block
    /// gives unconfigured rules.
    pub fn from_document(document: &Value) -> Self {
        document
            .get("machine_enforcement")
            .and_then(Value::as_object)
            .and_then(|block| Self::from_block(block).ok())
            .unwrap_or_default()
    }

    /// Parses a `machine_enforcement` block. Malformed scope fields are read
    /// as empty; a malformed permission flag or time window is an error,
    /// because reading it loosely could allow more than the operator meant.
    pub fn from_block(block: &Map<String, Value>) -> Result<Self, String> {
        let flag = |name: &str| match block.get(name) {
            None => Ok(false),
            Some(Value::Bool(flag)) => Ok(*flag),
            Some(_) => Err(format!("machine_enforcement.{name} must be a JSON boolean")),
        };
        let mut rules = Self {
            configured: false,
            allow_cloud_metadata: flag("allow_cloud_metadata")?,
            allow_sensitive_tlds: flag("allow_sensitive_tlds")?,
            in_scope: rule::parse_rules(block.get("in_scope")),
            out_of_scope: rule::parse_rules(block.get("out_of_scope")),
            forbidden_destinations: parse_strings(block.get("forbidden_destinations")),
            forbidden_commands: parse_strings(block.get("forbidden_command_patterns")),
            windows: Windows::parse(block)?,
        };
        rules.configured = !rules.in_scope.is_empty()
            || !rules.out_of_scope.is_empty()
            || !rules.forbidden_destinations.is_empty()
            || !rules.forbidden_commands.is_empty()
            || !rules.windows.is_empty();
        Ok(rules)
    }

    /// Whether the engagement has an authorized scope at all.
    pub fn has_scope(&self) -> bool {
        self.configured && !self.in_scope.is_empty()
    }

    /// Checks one host or address.
    pub fn evaluate_target(&self, target: &str) -> Decision {
        if !self.configured {
            return Decision::unconfigured();
        }
        if strip(target).is_empty() {
            return Decision::refuse(
                "INVALID_TARGET",
                "empty target host; refusing egress (fail-closed)",
            );
        }
        if self.in_scope.is_empty() {
            return Decision::refuse("ROE_CONFIG_MISSING", EMPTY_SCOPE);
        }
        if let Some(refusal) = self.denial(target) {
            return refusal;
        }
        let shown = python_repr_str(target);
        match self.in_scope.iter().find(|rule| rule.covers(target, false)) {
            Some(ScopeRule { pattern, .. }) => Decision::allow(
                "IN_SCOPE",
                format!(
                    "{shown} matches in-scope entry {}",
                    python_repr_str(pattern)
                ),
            )
            .matching(pattern),
            None => Decision::refuse("NOT_IN_SCOPE", format!("{shown} matches no in-scope entry"))
                .risk("medium"),
        }
    }

    fn denial(&self, target: &str) -> Option<Decision> {
        let shown = python_repr_str(target);
        let metadata = if self.allow_cloud_metadata {
            &[][..]
        } else {
            &METADATA_HOSTS[..]
        };
        let forbidden = self.forbidden_destinations.iter().map(String::as_str);
        let mut forbidden = forbidden.chain(metadata.iter().copied());
        if let Some(pattern) =
            forbidden.find(|pattern| ScopeRule::auto(pattern).covers(target, false))
        {
            let detail = format!(
                "{shown} matches forbidden destination {}",
                python_repr_str(pattern)
            );
            return Some(Decision::refuse("FORBIDDEN_DESTINATION", detail).matching(pattern));
        }
        if let Some(tld) = rule::sensitive_tld(target).filter(|_| !self.allow_sensitive_tlds) {
            let detail = format!(
                "{shown} is on the high-collateral '{tld}' TLD; set allow_sensitive_tlds to scope it deliberately"
            );
            return Some(Decision::refuse("SENSITIVE_TLD", detail).matching(tld));
        }
        let mut denied = self.out_of_scope.iter();
        let ScopeRule { pattern, .. } = denied.find(|rule| rule.covers(target, true))?;
        let detail = format!(
            "{shown} matches out-of-scope entry {}",
            python_repr_str(pattern)
        );
        Some(Decision::refuse("OUT_OF_SCOPE", detail).matching(pattern))
    }

    /// Checks a shell command against the forbidden patterns. Python skips a
    /// pattern that it cannot compile. A pattern that cannot be decided here
    /// refuses instead, because it may be valid in Python.
    pub fn evaluate_command(&self, command: &str) -> Decision {
        if !self.configured {
            return Decision::unconfigured();
        }
        let allowed = Decision::allow("OK", "no rules matched".into());
        if command.is_empty() {
            return allowed;
        }
        for pattern in &self.forbidden_commands {
            let shown = python_repr_str(pattern);
            let detail = match try_regex(pattern).and_then(|regex| regex.is_match(command)) {
                Ok(false) => continue,
                Ok(true) => format!("command matched forbidden pattern {shown}"),
                Err(_) => format!("forbidden pattern {shown} cannot be evaluated; refusing"),
            };
            return Decision::refuse("FORBIDDEN_COMMAND", detail).matching(pattern);
        }
        allowed
    }

    /// Checks a time against the blackout and authorized windows.
    pub fn evaluate_time<Tz: chrono::TimeZone>(&self, now: chrono::DateTime<Tz>) -> Decision
    where
        Tz::Offset: std::fmt::Display,
    {
        if self.configured {
            self.windows.evaluate(now)
        } else {
            Decision::unconfigured()
        }
    }
}

fn parse_strings(items: Option<&Value>) -> Vec<String> {
    let items = items.and_then(Value::as_array).into_iter().flatten();
    items
        .filter_map(Value::as_str)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
mod tests;
