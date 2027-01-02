//! Canonical subdomain list loaded from the embedded `subdomains.yaml` asset.
//!
//! Parity port of `decepticon.skill_audit.canonical`.

use std::collections::HashSet;
use std::sync::LazyLock;

use serde::Deserialize;

/// Raw contents of the packaged canonical subdomains YAML.
pub const SUBDOMAINS_YAML: &str = include_str!("subdomains.yaml");

#[derive(Debug, Deserialize)]
struct CanonicalDoc {
    canonical: Vec<String>,
}

static CANONICAL_SUBDOMAINS: LazyLock<HashSet<String>> = LazyLock::new(|| {
    parse_canonical_subdomains(SUBDOMAINS_YAML)
        .expect("embedded skill_audit/subdomains.yaml must be valid")
});

/// Parse a canonical subdomain YAML document into a set of subdomain names.
pub fn parse_canonical_subdomains(raw_yaml: &str) -> Result<HashSet<String>, String> {
    let doc: CanonicalDoc = serde_yaml::from_str(raw_yaml)
        .map_err(|err| format!("invalid canonical subdomains YAML: {err}"))?;
    Ok(doc.canonical.into_iter().collect())
}

/// Return the canonical subdomain set.
pub fn canonical_subdomains() -> &'static HashSet<String> {
    &CANONICAL_SUBDOMAINS
}
