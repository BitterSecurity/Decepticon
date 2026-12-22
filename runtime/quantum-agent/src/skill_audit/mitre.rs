//! MITRE ATT&CK / ATLAS ID format validation.
//!
//! Parity port of `decepticon.skill_audit.mitre`.

use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_yaml::Value;

static ENT_OR_MOBILE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^T\d{4}(?:\.\d{3})?$").expect("valid enterprise regex"));
static ICS_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^T0\d{3}(?:\.\d{3})?$").expect("valid ics regex"));
static ATLAS_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^AML\.T\d{4}(?:\.\d{3})?$").expect("valid atlas regex"));

/// Format-level classification of a MITRE ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MitreMatrix {
    EnterpriseOrMobile,
    Ics,
    Atlas,
}

/// Return the matrix of a MITRE ID, or `None` if the format is invalid.
pub fn classify_mitre_id(raw: &str) -> Option<MitreMatrix> {
    let candidate = raw.trim();
    if candidate.is_empty() {
        return None;
    }
    // ICS namespace (T0xxx) is more specific than Enterprise (Txxxx) — check first.
    if ICS_RE.is_match(candidate) {
        return Some(MitreMatrix::Ics);
    }
    if ENT_OR_MOBILE_RE.is_match(candidate) {
        return Some(MitreMatrix::EnterpriseOrMobile);
    }
    if ATLAS_RE.is_match(candidate) {
        return Some(MitreMatrix::Atlas);
    }
    None
}

/// Normalize a frontmatter `mitre_attack` (or `aatmf_tactic`) value into a list of strings.
///
/// Accepts a YAML sequence, a comma-separated string, a scalar, or `None`/`Null`.
pub fn coerce_mitre_list(raw: Option<&Value>) -> Vec<String> {
    let Some(value) = raw else {
        return Vec::new();
    };
    match value {
        Value::Null => Vec::new(),
        Value::Sequence(items) => items
            .iter()
            .filter_map(yaml_scalar_to_string)
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .collect(),
        Value::String(s) => s
            .split(',')
            .map(|token| token.trim().to_owned())
            .filter(|token| !token.is_empty())
            .collect(),
        other => yaml_scalar_to_string(other)
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .into_iter()
            .collect(),
    }
}

fn yaml_scalar_to_string(value: &Value) -> Option<String> {
    match value {
        Value::Null => Some("None".to_owned()),
        Value::Bool(b) => Some(if *b { "True" } else { "False" }.to_owned()),
        Value::Number(n) => Some(n.to_string()),
        Value::String(s) => Some(s.clone()),
        Value::Sequence(_) | Value::Mapping(_) | Value::Tagged(_) => serde_yaml::to_string(value)
            .ok()
            .map(|s| s.trim().to_owned()),
    }
}
