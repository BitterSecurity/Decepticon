//! Machine-checkable contracts for specialized research capabilities.
//!
//! Parity port of `decepticon.capabilities.contracts`.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_yaml::{Mapping, Value};

use super::frontmatter::parse_frontmatter;

/// Specialist lanes with separate evidence and lab requirements.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CapabilityLane {
    Web,
    Web3,
    ReverseEngineering,
    ActiveDirectory,
    WindowsInternals,
    GameSecurity,
}

impl CapabilityLane {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Web => "web",
            Self::Web3 => "web3",
            Self::ReverseEngineering => "reverse-engineering",
            Self::ActiveDirectory => "active-directory",
            Self::WindowsInternals => "windows-internals",
            Self::GameSecurity => "game-security",
        }
    }

    pub(crate) fn parse(raw: &str) -> Option<Self> {
        match raw {
            "web" => Some(Self::Web),
            "web3" => Some(Self::Web3),
            "reverse-engineering" => Some(Self::ReverseEngineering),
            "active-directory" => Some(Self::ActiveDirectory),
            "windows-internals" => Some(Self::WindowsInternals),
            "game-security" => Some(Self::GameSecurity),
            _ => None,
        }
    }
}

/// Only environments suitable for authorized research are contractable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ScopeClass {
    AuthorizedTarget,
    IsolatedLab,
}

impl ScopeClass {
    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "authorized-target" => Some(Self::AuthorizedTarget),
            "isolated-lab" => Some(Self::IsolatedLab),
            _ => None,
        }
    }
}

/// Required operational invariants for one specialist skill.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityContract {
    pub lane: CapabilityLane,
    pub scope: ScopeClass,
    pub environment: Vec<String>,
    pub required_tools: Vec<String>,
    pub evidence: Vec<String>,
    pub verification: String,
    pub negative_control: String,
    pub scorecard: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub benchmark: Option<String>,
}

/// A contract parse error attached to the owning skill file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContractIssue {
    pub path: String,
    pub detail: String,
}

/// A validated contract and the skill that declares it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredContract {
    pub path: PathBuf,
    pub skill_name: String,
    pub contract: CapabilityContract,
}

const ALLOWED_FIELDS: &[&str] = &[
    "lane",
    "scope",
    "environment",
    "required_tools",
    "evidence",
    "verification",
    "negative_control",
    "scorecard",
    "benchmark",
];

/// Return schema violations for an optional `capability_contract` block inside `metadata`.
pub fn validate_contract_metadata(metadata: Option<&Value>) -> Vec<String> {
    let Some(Value::Mapping(meta_map)) = metadata else {
        return Vec::new();
    };
    let key = Value::String("capability_contract".to_owned());
    let Some(raw_contract) = meta_map.get(&key) else {
        return Vec::new();
    };
    match parse_contract_value(raw_contract) {
        Ok(_) => Vec::new(),
        Err(details) => details,
    }
}

/// Parse and strictly validate a `capability_contract` YAML value.
pub fn parse_contract_value(raw_contract: &Value) -> Result<CapabilityContract, Vec<String>> {
    let Value::Mapping(map) = raw_contract else {
        return Err(vec![
            "metadata.capability_contract must be a YAML mapping".to_owned(),
        ]);
    };

    let mut errors = Vec::new();

    // Reject unknown keys (Pydantic extra="forbid").
    for k in map.keys() {
        let key_str = k.as_str().unwrap_or("<non-string>");
        if !ALLOWED_FIELDS.contains(&key_str) {
            errors.push(format!(
                "metadata.capability_contract.{key_str}: Extra inputs are not permitted"
            ));
        }
    }

    let lane = parse_lane(map, &mut errors);
    let scope = parse_scope(map, &mut errors);
    let environment = parse_unique_nonempty_list(map, "environment", &mut errors);
    let required_tools = parse_unique_nonempty_list(map, "required_tools", &mut errors);
    let evidence = parse_unique_nonempty_list(map, "evidence", &mut errors);
    let verification = parse_nonempty_string(map, "verification", &mut errors);
    let negative_control = parse_nonempty_string(map, "negative_control", &mut errors);
    let scorecard = parse_unique_nonempty_list(map, "scorecard", &mut errors);
    let benchmark = parse_optional_string(map, "benchmark", &mut errors);

    if !errors.is_empty() {
        return Err(errors);
    }

    Ok(CapabilityContract {
        lane: lane.expect("lane present when errors empty"),
        scope: scope.expect("scope present when errors empty"),
        environment,
        required_tools,
        evidence,
        verification: verification.expect("verification present when errors empty"),
        negative_control: negative_control.expect("negative_control present when errors empty"),
        scorecard,
        benchmark,
    })
}

fn get_field<'a>(map: &'a Mapping, name: &str) -> Option<&'a Value> {
    map.get(Value::String(name.to_owned()))
}

fn parse_lane(map: &Mapping, errors: &mut Vec<String>) -> Option<CapabilityLane> {
    let Some(val) = get_field(map, "lane") else {
        errors.push("metadata.capability_contract.lane: Field required".to_owned());
        return None;
    };
    let Some(s) = val.as_str() else {
        errors.push("metadata.capability_contract.lane: Input should be a valid string".to_owned());
        return None;
    };
    match CapabilityLane::parse(s) {
        Some(lane) => Some(lane),
        None => {
            errors.push(format!(
                "metadata.capability_contract.lane: Input should be 'web', 'web3', 'reverse-engineering', 'active-directory', 'windows-internals' or 'game-security' (got {s:?})"
            ));
            None
        }
    }
}

fn parse_scope(map: &Mapping, errors: &mut Vec<String>) -> Option<ScopeClass> {
    let Some(val) = get_field(map, "scope") else {
        errors.push("metadata.capability_contract.scope: Field required".to_owned());
        return None;
    };
    let Some(s) = val.as_str() else {
        errors
            .push("metadata.capability_contract.scope: Input should be a valid string".to_owned());
        return None;
    };
    match ScopeClass::parse(s) {
        Some(scope) => Some(scope),
        None => {
            errors.push(format!(
                "metadata.capability_contract.scope: Input should be 'authorized-target' or 'isolated-lab' (got {s:?})"
            ));
            None
        }
    }
}

fn parse_nonempty_string(map: &Mapping, field: &str, errors: &mut Vec<String>) -> Option<String> {
    let Some(val) = get_field(map, field) else {
        errors.push(format!(
            "metadata.capability_contract.{field}: Field required"
        ));
        return None;
    };
    let Some(s) = val.as_str() else {
        errors.push(format!(
            "metadata.capability_contract.{field}: Input should be a valid string"
        ));
        return None;
    };
    if s.is_empty() {
        errors.push(format!(
            "metadata.capability_contract.{field}: String should have at least 1 character"
        ));
        return None;
    }
    Some(s.to_owned())
}

fn parse_optional_string(map: &Mapping, field: &str, errors: &mut Vec<String>) -> Option<String> {
    let val = get_field(map, field)?;
    match val {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        _ => {
            errors.push(format!(
                "metadata.capability_contract.{field}: Input should be a valid string"
            ));
            None
        }
    }
}

fn parse_unique_nonempty_list(map: &Mapping, field: &str, errors: &mut Vec<String>) -> Vec<String> {
    let Some(val) = get_field(map, field) else {
        errors.push(format!(
            "metadata.capability_contract.{field}: Field required"
        ));
        return Vec::new();
    };
    let Some(seq) = val.as_sequence() else {
        errors.push(format!(
            "metadata.capability_contract.{field}: Input should be a valid list"
        ));
        return Vec::new();
    };
    if seq.is_empty() {
        errors.push(format!(
            "metadata.capability_contract.{field}: List should have at least 1 item"
        ));
        return Vec::new();
    }
    let mut cleaned = Vec::with_capacity(seq.len());
    let mut seen = HashSet::with_capacity(seq.len());
    for item in seq {
        let Some(s) = item.as_str() else {
            errors.push(format!(
                "metadata.capability_contract.{field}: entries must be non-empty strings"
            ));
            return Vec::new();
        };
        let trimmed = s.trim();
        if trimmed.is_empty() {
            errors.push(format!(
                "metadata.capability_contract.{field}: entries must be non-empty strings"
            ));
            return Vec::new();
        }
        if !seen.insert(trimmed.to_owned()) {
            errors.push(format!(
                "metadata.capability_contract.{field}: entries must be unique"
            ));
            return Vec::new();
        }
        cleaned.push(trimmed.to_owned());
    }
    cleaned
}

/// Load every declared capability contract under `skills_root`.
///
/// Legacy skills without a contract remain loadable. A skill that opts into a
/// contract is validated strictly.
pub fn discover_contracts(skills_root: &Path) -> (Vec<DiscoveredContract>, Vec<ContractIssue>) {
    let mut contracts = Vec::new();
    let mut issues = Vec::new();

    for skill_path in super::collect_skill_files(skills_root) {
        let text = match std::fs::read_to_string(&skill_path) {
            Ok(content) => content,
            Err(err) => {
                issues.push(ContractIssue {
                    path: skill_path.display().to_string(),
                    detail: format!("failed to read file: {err}"),
                });
                continue;
            }
        };
        let (frontmatter, _) = match parse_frontmatter(&text) {
            Ok(parsed) => parsed,
            Err(err) => {
                issues.push(ContractIssue {
                    path: skill_path.display().to_string(),
                    detail: err.to_string(),
                });
                continue;
            }
        };

        let metadata = frontmatter.get(Value::String("metadata".to_owned()));
        let Some(Value::Mapping(meta_map)) = metadata else {
            continue;
        };
        let Some(raw_contract) = meta_map.get(Value::String("capability_contract".to_owned()))
        else {
            continue;
        };

        match parse_contract_value(raw_contract) {
            Ok(contract) => {
                let skill_name = frontmatter
                    .get(Value::String("name".to_owned()))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .trim()
                    .to_owned();
                contracts.push(DiscoveredContract {
                    path: skill_path,
                    skill_name,
                    contract,
                });
            }
            Err(details) => {
                for detail in details {
                    issues.push(ContractIssue {
                        path: skill_path.display().to_string(),
                        detail,
                    });
                }
            }
        }
    }

    (contracts, issues)
}
