//! Target normalization shared with `decepticon_core.types.roe` through the
//! vectors in `packages/decepticon-core/tests/testdata/roe-target-vectors.json`.
//! Non-ASCII hosts are rejected here, while Python IDNA-encodes them.

use crate::internal::platform::go::{Error, quote};
use crate::internal::platform::goaddr::{is_ip, masked, parse_prefix};
use crate::internal::platform::gourl::GoUrl;

const NO_TARGET: &str = "engagement scope requires at least one in-scope target";

/// The enforced scope, and the entries that no DNS or IP target can match.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct ScopeLists {
    pub in_scope: Vec<String>,
    pub out_of_scope: Vec<String>,
    pub dropped: Vec<String>,
}

impl ScopeLists {
    pub fn require_target(&self) -> Result<(), Error> {
        if self.in_scope.is_empty() {
            return Err(Error::new(NO_TARGET));
        }
        Ok(())
    }
}

/// Entries are separated by commas and ASCII white space.
pub(super) fn split_scope_targets(targets: &str) -> Vec<&str> {
    targets
        .split([',', ' ', '\t', '\n', '\r', '\x0c'])
        .filter(|part| !part.is_empty())
        .collect()
}

fn normalize_hostname(host: &str) -> Result<String, Error> {
    let trimmed = host.trim().trim_end_matches('.');
    // Go lowers one character to one character.
    let lower = |c: char| c.to_lowercase().next().unwrap_or(c);
    let value: String = trimmed.chars().map(lower).collect();
    if value.is_ascii() {
        return Ok(value);
    }
    Err(Error::new(format!(
        "non-ASCII hostname {}: pass the punycode (xn--) form instead",
        quote(host)
    )))
}

/// Reduces one entry to a scope pattern.
pub(super) fn normalize_scope_target(raw: &str) -> Result<String, Error> {
    let value = raw.trim();
    if value.contains("://") || value.starts_with("//") {
        let url = GoUrl::parse(value)
            .map_err(|cause| Error::new(format!("parse target {}: {cause}", quote(raw))))?;
        return normalize_hostname(url.hostname());
    }
    if let Some(prefix) = parse_prefix(value) {
        return Ok(masked(prefix));
    }
    let host = bare_host(value);
    if host.trim_matches(['*', '.']).is_empty() {
        // Stripping trailing dots would turn the dead "*." into the dangerously
        // broad "*", so these stay as they are for `is_dead_pattern`.
        return Ok(host.to_owned());
    }
    normalize_hostname(host)
}

/// The host of `host:port`, `host/path`, `user@host:path` or `[v6]:port`.
fn bare_host(value: &str) -> &str {
    let value = value.split('/').next().unwrap_or_default();
    let value = value.rsplit('@').next().unwrap_or_default();
    if let Some(rest) = value.strip_prefix('[') {
        return rest.split(']').next().unwrap_or_default();
    }
    if looks_like_ipv6(value) {
        return value;
    }
    value.split(':').next().unwrap_or_default()
}

pub(super) fn looks_like_ipv6(value: &str) -> bool {
    if is_ip(value) {
        return value.contains(':');
    }
    value.matches(':').count() > 1
}

pub(super) fn is_dead_pattern(pattern: &str) -> bool {
    if is_ip(pattern) || parse_prefix(pattern).is_some() {
        return false;
    }
    let known = |c: u8| matches!(c, b'a'..=b'z' | b'0'..=b'9' | b'.' | b'-' | b'*' | b'?' | b':');
    if pattern.is_empty() || !pattern.bytes().all(known) {
        return true;
    }
    let has_empty_label = |name: &str| name.split('.').any(str::is_empty);
    if let Some(name) = pattern.strip_prefix("*.") {
        return has_empty_label(name);
    }
    !pattern.contains(['*', '?']) && has_empty_label(pattern)
}

/// The usable patterns in first-seen order without repeats, and the dropped ones.
pub(super) fn dedupe_scope_targets(
    fragments: &[impl AsRef<str>],
) -> Result<(Vec<String>, Vec<String>), Error> {
    let (mut kept, mut dropped) = (Vec::new(), Vec::new());
    for raw in fragments {
        let pattern = normalize_scope_target(raw.as_ref())?;
        if pattern.is_empty() {
            continue;
        }
        if is_dead_pattern(&pattern) {
            dropped.push(pattern);
        } else if !kept.contains(&pattern) {
            kept.push(pattern);
        }
    }
    Ok((kept, dropped))
}

/// Compiles the creation inputs into the machine scope. Without a usable
/// in-scope target there is no engagement.
pub(super) fn build_scope_lists(targets: &str, out_of_scope: &str) -> Result<ScopeLists, Error> {
    let (in_scope, mut dropped) = dedupe_scope_targets(&split_scope_targets(targets))?;
    let (out_of_scope, dropped_out) = dedupe_scope_targets(&split_scope_targets(out_of_scope))?;
    dropped.extend(dropped_out);
    let lists = ScopeLists {
        in_scope,
        out_of_scope,
        dropped,
    };
    lists.require_target()?;
    Ok(lists)
}
