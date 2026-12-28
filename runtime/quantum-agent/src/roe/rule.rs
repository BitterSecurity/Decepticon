//! One in-scope or out-of-scope entry, and how it matches a host or an address.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use ipnet::IpNet;
use regex::RegexBuilder;
use serde_json::Value;

use crate::evidence::python_repr;
use crate::python_tool::{strip, truthy};
use crate::python_url::SplitUrl;

/// High-collateral domains that an operator has to scope deliberately.
const SENSITIVE_TLDS: [&str; 4] = [".gov", ".mil", ".edu", ".int"];

#[derive(Clone, Debug, PartialEq)]
pub struct ScopeRule {
    pub pattern: String,
    /// `auto`, or what the operator declared: `cidr`, `domain-glob`, `host`.
    pub kind: String,
}

impl ScopeRule {
    pub fn auto(pattern: &str) -> Self {
        Self::new(pattern, "auto")
    }

    pub fn new(pattern: &str, kind: &str) -> Self {
        Self {
            pattern: pattern.into(),
            kind: kind.into(),
        }
    }

    fn resolved_kind(&self) -> &str {
        if self.kind != "auto" {
            &self.kind
        } else if parse_network(&self.pattern).is_some() {
            "cidr"
        } else if self.pattern.contains(['*', '?']) {
            "domain-glob"
        } else {
            "host"
        }
    }

    /// The host part of a rule, or `None` when its URL form cannot be a network rule.
    fn network_pattern(&self, deny: bool) -> Option<String> {
        let lowered = self.pattern.to_lowercase();
        if !lowered.starts_with("http://") && !lowered.starts_with("https://") {
            return Some(self.pattern.clone());
        }
        let parsed = SplitUrl::parse(&self.pattern).ok()?;
        let host = parsed.hostname();
        if !matches!(self.kind.as_str(), "auto" | "host")
            || host.is_empty()
            || parsed.has_credentials()
            || (!deny && !names_whole_host(&parsed))
        {
            return None;
        }
        Some(host)
    }

    /// The rule as its kind and the pattern that is compared with a target.
    pub fn identity(&self, deny: bool) -> Option<(&str, String)> {
        let pattern = self.network_pattern(deny)?;
        let kind = if pattern == self.pattern {
            self.resolved_kind()
        } else {
            "host"
        };
        Some((kind, pattern))
    }

    /// A trailing dot names the same host, so it is dropped on both sides.
    pub fn covers(&self, target: &str, deny: bool) -> bool {
        let Some((kind, pattern)) = self.identity(deny) else {
            return false;
        };
        let target = target.trim_end_matches('.');
        match kind {
            "cidr" => parse_network(&pattern)
                .zip(parse_address(target))
                .is_some_and(|(network, address)| network.contains(&address)),
            "domain-glob" => matches_domain_glob(pattern.trim_end_matches('.'), target),
            _ => pattern.trim_end_matches('.').to_lowercase() == target.to_lowercase(),
        }
    }
}

/// Whether a URL has nothing that narrows it to a part of its host.
fn names_whole_host(url: &SplitUrl) -> bool {
    let default_port = if url.scheme == "https" { 443 } else { 80 };
    matches!(url.path.as_str(), "" | "/")
        && url.query.is_empty()
        && url.fragment.is_empty()
        && matches!(url.port(), Ok(port) if port.is_none_or(|port| port == default_port))
}

pub(super) fn parse_rules(items: Option<&Value>) -> Vec<ScopeRule> {
    let Some(Value::Array(items)) = items else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| match item {
            Value::String(pattern) if !strip(pattern).is_empty() => Some(ScopeRule::auto(pattern)),
            Value::Object(rule) => {
                let target = rule.get("target").filter(|target| truthy(target))?;
                Some(ScopeRule {
                    pattern: text(target),
                    kind: rule.get("type").map_or_else(|| "auto".into(), text),
                })
            }
            _ => None,
        })
        .collect()
}

/// Python `str(value)`.
fn text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => python_repr(other),
    }
}

/// Matches a DNS glob without crossing label boundaries: `*` is one or more
/// characters of one label and `?` is exactly one. A wildcard grants neither
/// its apex nor deeper descendants.
pub fn matches_domain_glob(pattern: &str, candidate: &str) -> bool {
    let escaped = regex::escape(pattern)
        .replace(r"\*", "[^.]+")
        .replace(r"\?", "[^.]");
    RegexBuilder::new(&format!("^(?:{escaped})$"))
        .case_insensitive(true)
        .build()
        .is_ok_and(|regex| regex.is_match(candidate))
}

/// The domain under a clean `*.` glob (`*.example.com` gives `example.com`), or
/// nothing, so that a malformed pattern never widens a scope.
pub fn wildcard_base_domain(pattern: &str) -> String {
    let base = strip(pattern).strip_prefix("*.").unwrap_or_default();
    let base = base.trim_end_matches('.').to_lowercase();
    if base.contains(['*', '?', ':', '/']) || base.split('.').any(str::is_empty) {
        return String::new();
    }
    base
}

/// Python `ip_address(text)`.
pub(crate) fn parse_address(text: &str) -> Option<IpAddr> {
    if let Ok(address) = text.parse::<Ipv4Addr>() {
        return Some(address.into());
    }
    let address = match text.split_once('%') {
        Some((_, zone)) if zone.is_empty() || zone.contains('%') => return None,
        Some((address, _)) => address,
        None => text,
    };
    address.parse::<Ipv6Addr>().ok().map(IpAddr::V6)
}

/// Python `ip_network(text, strict=False)`: an address and a prefix length,
/// netmask or hostmask.
pub(crate) fn parse_network(text: &str) -> Option<IpNet> {
    let (address, mask) = match text.split_once('/') {
        Some((address, mask)) => (parse_address(address)?, Some(mask)),
        None => (parse_address(text)?, None),
    };
    let length = match mask {
        None if address.is_ipv4() => 32,
        None => 128,
        Some(mask) => prefix_length(mask, address.is_ipv4())?,
    };
    IpNet::new(address, length)
        .ok()
        .map(|network| network.trunc())
}

fn prefix_length(mask: &str, is_ipv4: bool) -> Option<u8> {
    if !mask.is_empty() && mask.bytes().all(|byte| byte.is_ascii_digit()) {
        return mask.parse().ok();
    }
    if !is_ipv4 {
        return None;
    }
    let mask = u32::from(mask.parse::<Ipv4Addr>().ok()?);
    let contiguous = |mask: u32| mask.leading_ones() + mask.trailing_zeros() >= 32;
    let length = if contiguous(mask) {
        mask.leading_ones()
    } else if contiguous(!mask) {
        mask.leading_zeros()
    } else {
        return None;
    };
    u8::try_from(length).ok()
}

/// The sensitive domain that `target` ends with. A port is left out first.
pub(super) fn sensitive_tld(target: &str) -> Option<&'static str> {
    let host = strip(target).to_lowercase();
    if host.is_empty() || parse_address(&host).is_some() {
        return None;
    }
    let host = match host.rsplit_once(':') {
        Some((base, port))
            if !base.is_empty()
                && !port.is_empty()
                && port.chars().all(|ch| ch.is_ascii_digit()) =>
        {
            base
        }
        _ => &host,
    };
    SENSITIVE_TLDS.into_iter().find(|tld| host.ends_with(tld))
}
