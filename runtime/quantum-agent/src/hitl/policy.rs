//! Which tool calls need an operator, and what happens without an answer.

use std::time::Duration;

use fancy_regex::Regex;
use serde_json::{Number, Value, json};

use crate::evidence::python_repr;
use crate::python_text::try_regex;
use crate::python_tool::truthy;

/// One approval rule. It applies to calls for an objective with its technique
/// tag, and to tools whose name matches its pattern.
#[derive(Clone, Debug, PartialEq)]
pub struct ApprovalPolicyRule {
    pub technique_tag: Option<String>,
    /// A Python regular expression, searched in the tool name.
    pub tool_pattern: Option<String>,
    pub timeout_seconds: Number,
    pub default_on_timeout: String,
    pub reason: String,
    /// Record the call and run it at once; no operator decision is awaited.
    pub audit_only: bool,
}

impl Default for ApprovalPolicyRule {
    fn default() -> Self {
        Self {
            technique_tag: None,
            tool_pattern: None,
            // Python's default is a float, and operators see `300.0`.
            timeout_seconds: Number::from_f64(300.0).unwrap_or_else(|| 300.into()),
            default_on_timeout: "deny".into(),
            reason: String::new(),
            audit_only: false,
        }
    }
}

impl ApprovalPolicyRule {
    fn for_technique(tag: &str, seconds: u64, reason: &str) -> Self {
        Self {
            technique_tag: Some(tag.into()),
            timeout_seconds: seconds.into(),
            reason: reason.into(),
            ..Self::default()
        }
    }

    fn for_tool(pattern: &str, seconds: u64, reason: &str) -> Self {
        Self {
            tool_pattern: Some(pattern.into()),
            timeout_seconds: seconds.into(),
            reason: reason.into(),
            ..Self::default()
        }
    }

    pub(super) fn seconds(&self) -> f64 {
        self.timeout_seconds.as_f64().unwrap_or(0.0)
    }

    pub(super) fn timeout(&self) -> Duration {
        let seconds = self.seconds().max(0.0);
        Duration::try_from_secs_f64(seconds).unwrap_or(Duration::MAX)
    }

    pub(super) fn wire(&self) -> Value {
        json!({
            "technique_tag": self.technique_tag,
            "tool_pattern": self.tool_pattern,
            "timeout_seconds": self.timeout_seconds,
            "default_on_timeout": self.default_on_timeout,
            "audit_only": self.audit_only,
        })
    }
}

/// The rules that apply when the operator turns approvals on.
pub fn default_high_impact_policy() -> Vec<ApprovalPolicyRule> {
    vec![
        ApprovalPolicyRule::for_technique(
            "T1003",
            300,
            "OS Credential Dumping (T1003) requires operator approval.",
        ),
        ApprovalPolicyRule::for_technique(
            "T1486",
            600,
            "Data Encrypted for Impact (T1486) — destructive operation.",
        ),
        ApprovalPolicyRule::for_technique(
            "T1485",
            600,
            "Data Destruction (T1485) — destructive operation.",
        ),
        ApprovalPolicyRule::for_tool(
            r"^(sliver_implant|sliver_generate|c2_deploy)",
            300,
            "C2 implant deployment requires explicit operator approval.",
        ),
        ApprovalPolicyRule::for_tool(
            r"^(sigma_to|yara_to)_",
            180,
            "Pushing detection rules to production SIEM/EDR requires approval.",
        ),
        ApprovalPolicyRule {
            default_on_timeout: "allow".into(),
            audit_only: true,
            ..ApprovalPolicyRule::for_tool(
                r"^bash$",
                0,
                "(informational) bash invocation logged for audit only.",
            )
        },
    ]
}

/// Rules whose patterns are compiled. The first rule that applies is used.
pub(super) struct CompiledPolicy(Vec<(ApprovalPolicyRule, Option<Regex>)>);

impl CompiledPolicy {
    /// Fails on a pattern that cannot be compiled, so that a rule is never
    /// silently without effect.
    pub(super) fn new(rules: Vec<ApprovalPolicyRule>) -> Result<Self, String> {
        let compile = |rule: ApprovalPolicyRule| {
            let pattern = rule.tool_pattern.as_deref().filter(|text| !text.is_empty());
            let pattern = pattern.map(try_regex).transpose();
            let pattern = pattern.map_err(|error| {
                format!(
                    "invalid tool_pattern {}: {error}",
                    rule.tool_pattern.as_deref().unwrap_or_default()
                )
            })?;
            Ok((rule, pattern))
        };
        rules
            .into_iter()
            .map(compile)
            .collect::<Result<_, _>>()
            .map(Self)
    }

    pub(super) fn find(&self, tool: &str, state: &Value) -> Option<&ApprovalPolicyRule> {
        let tag = technique_tag(state).filter(|tag| !tag.is_empty());
        self.0.iter().find_map(|(rule, pattern)| {
            let tagged = tag.is_some() && rule.technique_tag == tag;
            // A search that gives up counts as a match: the operator decides.
            let named = pattern
                .as_ref()
                .is_some_and(|pattern| pattern.is_match(tool).unwrap_or(true));
            (tagged || named).then_some(rule)
        })
    }
}

/// Python `str(value)`.
pub(super) fn text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => python_repr(other),
    }
}

/// The ATT&CK technique of the objective that the run works on.
fn technique_tag(state: &Value) -> Option<String> {
    let objective = state.get("current_objective")?.as_object()?;
    let tag = ["technique_id", "mitre"]
        .iter()
        .find_map(|key| objective.get(*key).filter(|tag| truthy(tag)))?;
    match tag {
        Value::String(tag) => Some(tag.clone()),
        Value::Array(tags) => tags.first().map(text),
        _ => None,
    }
}
