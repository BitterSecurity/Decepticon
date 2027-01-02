//! Composed validation rules for `SKILL.md` files.
//!
//! Parity port of `decepticon.skill_audit.rules`.

use serde::{Deserialize, Serialize};
use serde_yaml::{Mapping, Value};

use super::aliases::resolve_subdomain;
use super::canonical::canonical_subdomains;
use super::contracts::validate_contract_metadata;
use super::frontmatter::parse_frontmatter;
use super::mitre::{classify_mitre_id, coerce_mitre_list};
use super::path_kind::is_offensive_path;

const REQUIRED_TOP_LEVEL: &[&str] = &["name", "description"];
const REQUIRED_METADATA: &[&str] = &["subdomain", "when_to_use"];

/// Stable identifier for each validation rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RuleId {
    #[serde(rename = "R-parse-error")]
    ParseError,
    #[serde(rename = "R-missing-required")]
    MissingRequired,
    #[serde(rename = "R-bad-subdomain")]
    BadSubdomain,
    #[serde(rename = "R-bad-mitre-format")]
    BadMitreFormat,
    #[serde(rename = "R-no-attribution")]
    NoAttribution,
    #[serde(rename = "R-duplicate-name")]
    DuplicateName,
    #[serde(rename = "R-bad-capability-contract")]
    BadCapabilityContract,
}

impl RuleId {
    /// Stable string code printed in reports (e.g. `R-bad-subdomain`).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ParseError => "R-parse-error",
            Self::MissingRequired => "R-missing-required",
            Self::BadSubdomain => "R-bad-subdomain",
            Self::BadMitreFormat => "R-bad-mitre-format",
            Self::NoAttribution => "R-no-attribution",
            Self::DuplicateName => "R-duplicate-name",
            Self::BadCapabilityContract => "R-bad-capability-contract",
        }
    }
}

/// A single failed rule against one `SKILL.md` file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Violation {
    pub path: String,
    pub rule_id: RuleId,
    pub detail: String,
}

impl Violation {
    pub fn new(path: impl Into<String>, rule_id: RuleId, detail: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            rule_id,
            detail: detail.into(),
        }
    }
}

/// Run every per-file rule against a single `SKILL.md` and return all violations.
pub fn validate_skill_file(path: &str, text: &str) -> Vec<Violation> {
    let (meta, _body) = match parse_frontmatter(text) {
        Ok(parsed) => parsed,
        Err(err) => return vec![Violation::new(path, RuleId::ParseError, err.to_string())],
    };

    let mut violations = Vec::new();
    violations.extend(check_required(path, &meta));
    violations.extend(check_subdomain(path, &meta));
    violations.extend(check_mitre(path, &meta));
    violations.extend(check_attribution(path, &meta));
    violations.extend(check_capability_contract(path, &meta));
    violations
}

fn get_map_value<'a>(map: &'a Mapping, key: &str) -> Option<&'a Value> {
    map.get(Value::String(key.to_owned()))
}

fn truthy_string(value: Option<&Value>) -> bool {
    value
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
}

fn check_required(path: &str, meta: &Mapping) -> Vec<Violation> {
    let mut out = Vec::new();
    for key in REQUIRED_TOP_LEVEL {
        if !truthy_string(get_map_value(meta, key)) {
            out.push(Violation::new(
                path,
                RuleId::MissingRequired,
                format!("top-level field '{key}' is missing or empty"),
            ));
        }
    }

    let metadata_val = get_map_value(meta, "metadata");
    let empty_map = Mapping::new();
    let metadata = match metadata_val {
        None | Some(Value::Null) => &empty_map,
        Some(Value::Mapping(m)) => m,
        Some(_) => {
            out.push(Violation::new(
                path,
                RuleId::MissingRequired,
                "metadata block must be a YAML mapping",
            ));
            return out;
        }
    };

    for key in REQUIRED_METADATA {
        if !truthy_string(get_map_value(metadata, key)) {
            out.push(Violation::new(
                path,
                RuleId::MissingRequired,
                format!("metadata.{key} is missing or empty"),
            ));
        }
    }

    out
}

fn check_subdomain(path: &str, meta: &Mapping) -> Vec<Violation> {
    let Some(Value::Mapping(metadata)) = get_map_value(meta, "metadata") else {
        return Vec::new();
    };
    let Some(raw) = get_map_value(metadata, "subdomain").and_then(Value::as_str) else {
        return Vec::new(); // already reported by R-missing-required
    };
    if raw.trim().is_empty() {
        return Vec::new();
    }
    let canonical = resolve_subdomain(raw);
    if !canonical_subdomains().contains(&canonical) {
        return vec![Violation::new(
            path,
            RuleId::BadSubdomain,
            format!("subdomain '{raw}' is not canonical and not an alias"),
        )];
    }
    Vec::new()
}

fn check_mitre(path: &str, meta: &Mapping) -> Vec<Violation> {
    let Some(Value::Mapping(metadata)) = get_map_value(meta, "metadata") else {
        return Vec::new();
    };
    let entries = coerce_mitre_list(get_map_value(metadata, "mitre_attack"));
    let mut out = Vec::new();
    for entry in entries {
        if classify_mitre_id(&entry).is_none() {
            out.push(Violation::new(
                path,
                RuleId::BadMitreFormat,
                format!("mitre_attack entry '{entry}' matches no accepted format"),
            ));
        }
    }
    out
}

fn check_attribution(path: &str, meta: &Mapping) -> Vec<Violation> {
    if !is_offensive_path(path) {
        return Vec::new();
    }
    let Some(Value::Mapping(metadata)) = get_map_value(meta, "metadata") else {
        return Vec::new();
    };
    let has_mitre = !coerce_mitre_list(get_map_value(metadata, "mitre_attack")).is_empty();
    let has_aatmf = !coerce_mitre_list(get_map_value(metadata, "aatmf_tactic")).is_empty();
    let has_upstream = truthy_string(get_map_value(metadata, "upstream_ref"));
    if has_mitre || has_aatmf || has_upstream {
        return Vec::new();
    }
    vec![Violation::new(
        path,
        RuleId::NoAttribution,
        "offensive skill has no mitre_attack, aatmf_tactic, or upstream_ref",
    )]
}

fn check_capability_contract(path: &str, meta: &Mapping) -> Vec<Violation> {
    let details = validate_contract_metadata(get_map_value(meta, "metadata"));
    details
        .into_iter()
        .map(|detail| Violation::new(path, RuleId::BadCapabilityContract, detail))
        .collect()
}
