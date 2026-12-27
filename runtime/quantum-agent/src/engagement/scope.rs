//! Target normalization for local engagement client adapters.

use std::collections::HashSet;
use std::net::IpAddr;

use ipnet::IpNet;
use url::Url;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopeLists {
    pub in_scope: Vec<String>,
    pub out_of_scope: Vec<String>,
    pub dropped: Vec<String>,
}

/// Normalize operator inputs before displaying a machine RoE proposal.
/// This does not approve or publish a RoE.
pub fn normalize_scope(targets: &[String], out_of_scope: &[String]) -> Result<ScopeLists, String> {
    let (in_scope, mut dropped) = normalize_list(targets)?;
    let (out_of_scope, dropped_out) = normalize_list(out_of_scope)?;
    dropped.extend(dropped_out);
    if in_scope.is_empty() {
        return Err("engagement RoE requires at least one in-scope target".into());
    }
    Ok(ScopeLists {
        in_scope,
        out_of_scope,
        dropped,
    })
}

/// The targets that are left out of a scope because nothing can match them.
pub fn dead_targets(inputs: &[String]) -> Vec<&str> {
    let fragments = inputs.iter().flat_map(|raw| fragments(raw));
    let is_dead = |raw: &&str| normalize_target(raw).is_ok_and(|pattern| is_dead(&pattern));
    fragments.filter(is_dead).collect()
}

fn normalize_list(inputs: &[String]) -> Result<(Vec<String>, Vec<String>), String> {
    let mut result = Vec::new();
    let mut dropped = Vec::new();
    let mut seen = HashSet::new();
    for raw in inputs {
        for fragment in fragments(raw) {
            let pattern = normalize_target(fragment)?;
            if pattern.is_empty() {
                continue;
            }
            if is_dead(&pattern) {
                dropped.push(pattern);
            } else if seen.insert(pattern.clone()) {
                result.push(pattern);
            }
        }
    }
    Ok((result, dropped))
}

fn fragments(raw: &str) -> impl Iterator<Item = &str> {
    let fragments = raw.split(|ch: char| ch == ',' || ch.is_whitespace());
    fragments.filter(|fragment| !fragment.is_empty())
}

fn normalize_target(raw: &str) -> Result<String, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(String::new());
    }
    if raw.contains("://") || raw.starts_with("//") {
        let authority = raw
            .strip_prefix("//")
            .or_else(|| raw.split_once("://").map(|(_, rest)| rest))
            .unwrap_or_default()
            .split(['/', '?', '#'])
            .next()
            .unwrap_or_default();
        let host_port = authority.rsplit('@').next().unwrap_or_default();
        if !host_port.is_ascii() {
            return Err(format!(
                "non-ASCII hostname {host_port:?}: pass the punycode (xn--) form instead"
            ));
        }
        let parsed = if raw.starts_with("//") {
            Url::parse(&format!("http:{raw}"))
        } else {
            Url::parse(raw)
        }
        .map_err(|error| format!("parse target {raw:?}: {error}"))?;
        let host = parsed.host_str().unwrap_or_default();
        return normalize_host(host.trim_start_matches('[').trim_end_matches(']'));
    }
    if raw.contains('/')
        && let Ok(prefix) = raw.parse::<IpNet>()
    {
        return Ok(prefix.trunc().to_string());
    }
    let mut value = raw.split('/').next().unwrap_or_default();
    if let Some((_, host)) = value.rsplit_once('@') {
        value = host;
    }
    if let Some(bracketed) = value.strip_prefix('[') {
        value = bracketed.split(']').next().unwrap_or_default();
    } else if value.parse::<IpAddr>().is_err()
        && value.bytes().filter(|ch| *ch == b':').count() <= 1
    {
        value = value.split(':').next().unwrap_or_default();
    }
    if value.trim_matches(['*', '.']).is_empty() {
        return Ok(value.to_owned());
    }
    normalize_host(value)
}

fn normalize_host(host: &str) -> Result<String, String> {
    if !host.is_ascii() {
        return Err(format!(
            "non-ASCII hostname {host:?}: pass the punycode (xn--) form instead"
        ));
    }
    Ok(host.trim().trim_end_matches('.').to_ascii_lowercase())
}

fn is_dead(pattern: &str) -> bool {
    if pattern.parse::<IpAddr>().is_ok() || pattern.parse::<IpNet>().is_ok() {
        return false;
    }
    if pattern.is_empty()
        || !pattern
            .bytes()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || b".-*?:".contains(&ch))
    {
        return true;
    }
    if let Some(body) = pattern.strip_prefix("*.") {
        return body.is_empty() || body.split('.').any(str::is_empty);
    }
    if pattern.contains(['*', '?']) {
        return false;
    }
    pattern.split('.').any(str::is_empty)
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;

    use super::*;

    #[derive(Deserialize)]
    struct Vectors {
        cases: Vec<Case>,
    }

    #[derive(Deserialize)]
    struct Case {
        name: String,
        targets: Vec<String>,
        out_of_scope: Vec<String>,
        in_scope: Vec<String>,
        out: Vec<String>,
        #[serde(default)]
        dropped: Vec<String>,
    }

    #[test]
    fn shared_go_python_vectors() {
        let vectors: Vectors = serde_json::from_str(include_str!(
            "../../../../packages/decepticon-core/tests/testdata/roe-target-vectors.json"
        ))
        .unwrap();
        assert_eq!(vectors.cases.len(), 12);
        for case in vectors.cases {
            let actual = normalize_scope(&case.targets, &case.out_of_scope).unwrap();
            assert_eq!(actual.in_scope, case.in_scope, "{} in_scope", case.name);
            assert_eq!(actual.out_of_scope, case.out, "{} out_of_scope", case.name);
            assert_eq!(actual.dropped, case.dropped, "{} dropped", case.name);
        }
    }

    #[test]
    fn empty_and_non_ascii_targets_are_rejected() {
        assert!(normalize_scope(&["*..".into()], &[]).is_err());
        let error = normalize_scope(&["élice.io".into()], &[]).unwrap_err();
        assert!(error.contains("punycode"));
        let error = normalize_scope(&["https://élice.io/path".into()], &[]).unwrap_err();
        assert!(error.contains("punycode"));
    }

    #[test]
    fn url_ipv6_host_matches_bare_ipv6_host() {
        let actual = normalize_scope(
            &[
                "https://[2001:db8::1]:8443/path".into(),
                "[2001:db8::1]:8443".into(),
            ],
            &[],
        )
        .unwrap();
        assert_eq!(actual.in_scope, ["2001:db8::1"]);
    }
}
