//! The closed vocabularies of the engagement graph.

use quantum_agent_harness::prelude::Fail;
use serde_json::Value;

use crate::python_tool::python_error;
use crate::python_value::python_repr;

/// Python `NodeKind`, in declaration order.
pub const NODE_KINDS: &[&str] = &[
    "Host",
    "Network",
    "Domain",
    "Service",
    "URL",
    "CloudResource",
    "Container",
    "User",
    "Group",
    "Credential",
    "Secret",
    "Session",
    "Vulnerability",
    "CVE",
    "Misconfiguration",
    "Weakness",
    "Repository",
    "SourceFile",
    "CodeLocation",
    "Contract",
    "Technique",
    "Entrypoint",
    "CrownJewel",
    "AttackPath",
    "Finding",
    "Candidate",
    "Hypothesis",
    "Patch",
    "DetectionFired",
    "DefenseAction",
    "ADUser",
    "ADComputer",
    "ADGroup",
    "ADDomain",
    "ADGPO",
    "ADOU",
    "ADContainer",
    "ADCertTemplate",
    "ADEnterpriseCA",
    "ADRootCA",
    "ADAIACA",
    "ADNTAuthStore",
    "ADIssuancePolicy",
    "ADLocalGroup",
    "Function",
    "StateVar",
    "Event",
    "CustomError",
    "Enum",
    "Struct",
    "Pragma",
    "Technology",
];

/// Python `EdgeKind`, in declaration order.
pub const EDGE_KINDS: &[&str] = &[
    "HOSTS",
    "RESOLVES_TO",
    "CONTAINS",
    "EXPOSES",
    "ROUTES_TO",
    "PART_OF",
    "MANAGES",
    "RUNS",
    "AUTHENTICATES_TO",
    "HAS_SESSION",
    "MEMBER_OF",
    "CAN_ACCESS",
    "ADMIN_TO",
    "OWNS",
    "GRANTS",
    "AFFECTS",
    "HAS_VULN",
    "EXPLOITS",
    "ENABLES",
    "LEAKS",
    "LEADS_TO",
    "DEFINED_IN",
    "INSTANCE_OF",
    "PIVOTS_TO",
    "ESCALATES_TO",
    "REACHES",
    "STARTS_AT",
    "STEP",
    "USES",
    "VALIDATES",
    "DERIVED_FROM",
    "PATCHES",
    "MAPS_TO",
    "DETECTED",
    "USES_RULE",
    "ALLOWED_TO_DELEGATE",
    "ALLOWED_TO_ACT",
    "HAS_SID_HISTORY",
    "GP_LINK",
    "PUBLISHED_TO",
    "HOSTS_CA_SERVICE",
    "OID_GROUP_LINK",
    "ROOT_CA_FOR",
    "ISSUED_SIGNED_BY",
    "TRUSTED_FOR_NTAUTH",
    "DUMP_SMSA_PASSWORD",
    "MEMBER_OF_LOCAL_GROUP",
    "SAME_FOREST_TRUST",
    "CROSS_FOREST_TRUST",
    "ABUSE_TGT_DELEGATION",
    "SPOOF_SID_HISTORY",
    "ADCS_ESC1",
    "ADCS_ESC2",
    "ADCS_ESC3",
    "ADCS_ESC4",
    "ADCS_ESC5",
    "ADCS_ESC6A",
    "ADCS_ESC6B",
    "ADCS_ESC7",
    "ADCS_ESC8",
    "ADCS_ESC9A",
    "ADCS_ESC9B",
    "ADCS_ESC10A",
    "ADCS_ESC10B",
    "ADCS_ESC11",
    "ADCS_ESC12",
    "ADCS_ESC13",
    "ADCS_ESC14",
    "ADCS_ESC15",
    "ADCS_ESC16",
    "GOLDEN_CERT",
    "SYNC_LAPS_PASSWORD",
    "DCSYNC",
    "COERCE_AND_RELAY_NTLM_TO_ADCS",
    "COERCE_AND_RELAY_NTLM_TO_LDAP",
    "COERCE_AND_RELAY_NTLM_TO_LDAPS",
    "COERCE_AND_RELAY_NTLM_TO_SMB",
    "COERCE_TO_TGT",
    "HAS_TRUST_KEYS",
    "SYNCED_TO_ENTRA_USER",
    "SYNCED_TO_AD_USER",
    "WRITE_SPN",
    "READ_LAPS_PASSWORD",
    "READ_GMSA_PASSWORD",
    "ADD_KEY_CREDENTIAL_LINK",
    "ALL_EXTENDED_RIGHTS",
    "FORCE_CHANGE_PASSWORD",
    "MANAGE_CA",
    "MANAGE_CERTIFICATES",
    "GET_CHANGES",
    "GET_CHANGES_ALL",
    "OWNS_LIMITED_RIGHTS",
    "WRITE_OWNER_LIMITED_RIGHTS",
    "WRITE_DACL",
    "WRITE_OWNER",
    "GENERIC_ALL",
    "GENERIC_WRITE",
    "ADD_MEMBER",
    "ADD_SELF",
    "WRITE_GP_LINK",
    "WRITE_ACCOUNT_RESTRICTIONS",
    "CALLS",
];

/// Python `SEVERITY_SCORE`, lowest first.
pub const SEVERITY_SCORE: [(&str, f64); 5] = [
    ("info", 0.0),
    ("low", 3.0),
    ("medium", 5.5),
    ("high", 7.5),
    ("critical", 9.5),
];

/// Python `SEVERITY_COST_MULTIPLIER`.
pub const SEVERITY_COST_MULTIPLIER: [(&str, f64); 5] = [
    ("critical", 0.4),
    ("high", 0.6),
    ("medium", 1.0),
    ("low", 1.6),
    ("info", 2.5),
];

/// Python `TechnologyCategory`: half of a Technology node's key.
pub const TECHNOLOGY_CATEGORIES: [&str; 9] = [
    "ai-runtime",
    "ai-proxy",
    "ai-framework",
    "ai-sdk-client",
    "web-server",
    "web-framework",
    "cms",
    "language-runtime",
    "database",
];

/// Python `Enum(value)` for a closed list of names.
fn member(names: &[&'static str], value: &Value, class: &str) -> Result<&'static str, Fail> {
    names
        .iter()
        .find(|name| value.as_str() == Some(name))
        .copied()
        .ok_or_else(|| {
            let shown = python_repr(value);
            python_error("ValueError", format!("{shown} is not a valid {class}"))
        })
}

/// Python `NodeKind(value)`.
pub fn node_kind(value: &Value) -> Result<&'static str, Fail> {
    member(NODE_KINDS, value, "NodeKind")
}

/// Python `EdgeKind(value)`.
pub fn edge_kind(value: &Value) -> Result<&'static str, Fail> {
    member(EDGE_KINDS, value, "EdgeKind")
}

/// Python `SEVERITY_SCORE[Severity(value)]`.
pub fn severity_score(value: &Value) -> Result<f64, Fail> {
    let name = member(&SEVERITY_SCORE.map(|(name, _)| name), value, "Severity")?;
    let found = SEVERITY_SCORE.iter().find(|(known, _)| *known == name);
    Ok(found.map_or(0.0, |(_, score)| *score))
}

/// Python `technology_key(TechnologyCategory(category), name)`.
pub fn technology_key(category: &str, name: &str) -> Result<String, Fail> {
    let category = member(
        &TECHNOLOGY_CATEGORIES,
        &Value::from(category),
        "TechnologyCategory",
    )?;
    let lowered = name.to_lowercase();
    let is_space = |ch: char| ch.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&ch);
    let words: Vec<_> = lowered
        .split(is_space)
        .filter(|word| !word.is_empty())
        .collect();
    if words.is_empty() {
        return Err(python_error(
            "ValueError",
            "technology name must be non-empty",
        ));
    }
    Ok(format!("{category}:{}", words.join("-")))
}
