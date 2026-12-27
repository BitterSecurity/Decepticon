//! Fail-closed RoE gate for research tools that open connections from the host.
//!
//! These connections leave outside the OpenShell network boundary, so this gate
//! is their only scope check. Every way a RoE can be missing or malformed
//! refuses egress before a socket is opened.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::Path;
use std::sync::LazyLock;

use chrono::DateTime;
use quantum_agent_harness::prelude::Fail;
use regex::Regex;
use serde_json::{Map, Value, json};
use url::Url;

use super::probe_host::{HttpError, HttpRequest, HttpResponse, ProbeHost, send};
use super::python_text::to_text;
use super::python_url::{SplitUrl, httpx_url, url_join};
use crate::evidence::python_repr_str;
use crate::python_tool::{python_error, strip, truthy};
use crate::sandbox::roe::matches_domain_glob;

const MAX_REDIRECTS: usize = 5;
const METADATA_HOSTS: [&str; 5] = [
    "169.254.169.254",
    "fd00:ec2::254",
    "metadata.google.internal",
    "metadata.azure.com",
    "100.100.100.200",
];
const SENSITIVE_TLDS: [&str; 4] = [".gov", ".mil", ".edu", ".int"];
const UNCONFIGURED: &str = "machine RoE is not configured (missing, malformed, or empty plan/roe.json:machine_enforcement); refusing (fail-closed). Provision an engagement RoE with at least one in_scope target.";
const EMPTY_SCOPE: &str = "machine RoE has an empty in_scope allowlist; refusing target egress (fail-closed). Add at least one authorized in_scope target to plan/roe.json.";

#[derive(Clone, Debug, PartialEq)]
struct ScopeRule {
    pattern: String,
    kind: String,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct RoeRules {
    configured: bool,
    in_scope: Vec<ScopeRule>,
    out_of_scope: Vec<ScopeRule>,
    forbidden: Vec<String>,
    allow_cloud_metadata: bool,
    allow_sensitive_tlds: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Decision {
    pub allow: bool,
    pub code: &'static str,
    pub detail: String,
}

impl Decision {
    fn refuse(code: &'static str, detail: impl Into<String>) -> Self {
        Self {
            allow: false,
            code,
            detail: detail.into(),
        }
    }
}

impl RoeRules {
    /// Reads the RoE as the Python gate does: `$DECEPTICON_PLAN_DIR` first, then
    /// the workspace bound to this call. Without either there are no rules.
    pub(crate) fn load(host: &dyn ProbeHost, workspace: Option<&Path>) -> Self {
        let plan_dir = host
            .env("DECEPTICON_PLAN_DIR")
            .filter(|dir| !dir.is_empty());
        let path = match (plan_dir, workspace) {
            (Some(dir), _) => Path::new(&dir).join("roe.json"),
            (None, Some(workspace)) => workspace.join("plan/roe.json"),
            (None, None) => return Self::default(),
        };
        std::fs::read_to_string(path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .map_or_else(Self::default, |document: Value| {
                Self::from_document(&document)
            })
    }

    pub(crate) fn from_document(document: &Value) -> Self {
        document
            .get("machine_enforcement")
            .and_then(Value::as_object)
            .and_then(Self::parse)
            .unwrap_or_default()
    }

    /// `None` when a permission flag or a time window is malformed.
    fn parse(block: &Map<String, Value>) -> Option<Self> {
        let flag = |name: &str| match block.get(name) {
            None => Some(false),
            Some(value) => value.as_bool(),
        };
        let has_windows =
            valid_windows(block, "authorized_windows")? | valid_windows(block, "blackout_windows")?;
        let mut rules = Self {
            configured: false,
            in_scope: parse_rules(block.get("in_scope")),
            out_of_scope: parse_rules(block.get("out_of_scope")),
            forbidden: parse_strings(block.get("forbidden_destinations")),
            allow_cloud_metadata: flag("allow_cloud_metadata")?,
            allow_sensitive_tlds: flag("allow_sensitive_tlds")?,
        };
        rules.configured = has_windows
            || !rules.in_scope.is_empty()
            || !rules.out_of_scope.is_empty()
            || !rules.forbidden.is_empty()
            || !parse_strings(block.get("forbidden_command_patterns")).is_empty();
        Some(rules)
    }

    /// Whether the engagement has an authorized scope at all. Probes of a
    /// credential's issuer, which is never in scope itself, need at least this.
    pub(crate) fn authorizes_probes(&self) -> bool {
        self.configured && !self.in_scope.is_empty()
    }

    pub(crate) fn evaluate(&self, target: &str) -> Decision {
        if !self.configured {
            return Decision::refuse("ROE_CONFIG_MISSING", UNCONFIGURED);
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
            Some(rule) => Decision {
                allow: true,
                code: "IN_SCOPE",
                detail: format!(
                    "{shown} matches in-scope entry {}",
                    python_repr_str(&rule.pattern)
                ),
            },
            None => Decision::refuse("NOT_IN_SCOPE", format!("{shown} matches no in-scope entry")),
        }
    }

    fn denial(&self, target: &str) -> Option<Decision> {
        let shown = python_repr_str(target);
        let metadata = if self.allow_cloud_metadata {
            &[][..]
        } else {
            &METADATA_HOSTS[..]
        };
        let forbidden = self.forbidden.iter().map(String::as_str);
        for pattern in forbidden.chain(metadata.iter().copied()) {
            if ScopeRule::auto(pattern).covers(target, false) {
                return Some(Decision::refuse(
                    "FORBIDDEN_DESTINATION",
                    format!(
                        "{shown} matches forbidden destination {}",
                        python_repr_str(pattern)
                    ),
                ));
            }
        }
        if let Some(tld) = sensitive_tld(target).filter(|_| !self.allow_sensitive_tlds) {
            return Some(Decision::refuse(
                "SENSITIVE_TLD",
                format!(
                    "{shown} is on the high-collateral '{tld}' TLD; set allow_sensitive_tlds to scope it deliberately"
                ),
            ));
        }
        let rule = self
            .out_of_scope
            .iter()
            .find(|rule| rule.covers(target, true))?;
        Some(Decision::refuse(
            "OUT_OF_SCOPE",
            format!(
                "{shown} matches out-of-scope entry {}",
                python_repr_str(&rule.pattern)
            ),
        ))
    }
}

impl ScopeRule {
    fn auto(pattern: &str) -> Self {
        Self {
            pattern: pattern.into(),
            kind: "auto".into(),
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
        {
            return None;
        }
        if !deny {
            let default_port = if parsed.scheme == "https" { 443 } else { 80 };
            let port = parsed.port().ok()?;
            if !matches!(parsed.path.as_str(), "" | "/")
                || !parsed.query.is_empty()
                || !parsed.fragment.is_empty()
                || port.is_some_and(|port| port != default_port)
            {
                return None;
            }
        }
        Some(host)
    }

    /// A trailing dot names the same host, so it is dropped on both sides.
    fn covers(&self, target: &str, deny: bool) -> bool {
        let Some(pattern) = self.network_pattern(deny) else {
            return false;
        };
        let kind = if pattern == self.pattern {
            self.resolved_kind()
        } else {
            "host"
        };
        let target = target.trim_end_matches('.');
        match kind {
            "cidr" => parse_network(&pattern)
                .zip(parse_address(target))
                .is_some_and(|(network, address)| network_contains(network, address)),
            "domain-glob" => matches_domain_glob(pattern.trim_end_matches('.'), target),
            _ => pattern.trim_end_matches('.').to_lowercase() == target.to_lowercase(),
        }
    }
}

fn parse_rules(items: Option<&Value>) -> Vec<ScopeRule> {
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
                    pattern: to_text(target),
                    kind: rule.get("type").map_or_else(|| "auto".into(), to_text),
                })
            }
            _ => None,
        })
        .collect()
}

fn parse_strings(items: Option<&Value>) -> Vec<String> {
    let Some(Value::Array(items)) = items else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(Value::as_str)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Whether the block has windows under `name`; `None` when one is malformed.
fn valid_windows(block: &Map<String, Value>, name: &str) -> Option<bool> {
    let Some(windows) = block.get(name) else {
        return Some(false);
    };
    let windows = windows.as_array()?;
    for window in windows {
        let (start, end) = match window {
            Value::Object(window) => (window.get("start")?, window.get("end")?),
            Value::Array(pair) if pair.len() == 2 => (&pair[0], &pair[1]),
            _ => return None,
        };
        if parse_time(end)? <= parse_time(start)? {
            return None;
        }
    }
    Some(!windows.is_empty())
}

/// A subset of what `datetime.fromisoformat` takes; the rest counts as malformed.
pub(crate) fn parse_time(value: &Value) -> Option<DateTime<chrono::FixedOffset>> {
    let text = value.as_str()?;
    let text = match text.strip_suffix('Z') {
        Some(local) => format!("{local}+00:00"),
        None => text.to_owned(),
    };
    // chrono also takes one-digit fields and a 60th second; Python does not.
    static SHAPE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^\d{4}-\d\d-\d\d[T ]\d\d:\d\d(:[0-5]\d(\.\d+)?)?[+-]\d\d:\d\d$")
            .expect("valid regex")
    });
    if !SHAPE.is_match(&text) {
        return None;
    }
    [
        "%Y-%m-%dT%H:%M:%S%.f%:z",
        "%Y-%m-%d %H:%M:%S%.f%:z",
        "%Y-%m-%dT%H:%M%:z",
        "%Y-%m-%d %H:%M%:z",
    ]
    .iter()
    .find_map(|format| DateTime::parse_from_str(&text, format).ok())
}

fn parse_address(text: &str) -> Option<IpAddr> {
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
fn parse_network(text: &str) -> Option<(IpAddr, u32)> {
    let (address, mask) = match text.split_once('/') {
        Some((address, mask)) => (address, Some(mask)),
        None => (text, None),
    };
    let address = parse_address(address)?;
    let bits = if address.is_ipv4() { 32 } else { 128 };
    let Some(mask) = mask else {
        return Some((address, bits));
    };
    if !mask.is_empty() && mask.bytes().all(|byte| byte.is_ascii_digit()) {
        let length: u32 = mask.parse().ok()?;
        return (length <= bits).then_some((address, length));
    }
    if address.is_ipv6() {
        return None;
    }
    let mask = u32::from(mask.parse::<Ipv4Addr>().ok()?);
    let contiguous = |mask: u32| mask.leading_ones() + mask.trailing_zeros() >= 32;
    if contiguous(mask) {
        Some((address, mask.leading_ones()))
    } else {
        contiguous(!mask).then_some((address, mask.leading_zeros()))
    }
}

fn network_contains((network, length): (IpAddr, u32), address: IpAddr) -> bool {
    match (network, address) {
        (IpAddr::V4(network), IpAddr::V4(address)) => {
            let mask = u32::MAX.checked_shl(32 - length).unwrap_or(0);
            u32::from(network) & mask == u32::from(address) & mask
        }
        (IpAddr::V6(network), IpAddr::V6(address)) => {
            let mask = u128::MAX.checked_shl(128 - length).unwrap_or(0);
            u128::from(network) & mask == u128::from(address) & mask
        }
        _ => false,
    }
}

fn sensitive_tld(target: &str) -> Option<&'static str> {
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

/// The refusal fields every gated tool gives the agent, after `leading`.
pub(crate) fn refusal(
    leading: Map<String, Value>,
    host: &str,
    decision: &Decision,
) -> Map<String, Value> {
    let mut reply = leading;
    reply.insert("scope".into(), json!("refused"));
    reply.insert("reason_code".into(), json!(decision.code));
    reply.insert("reason_detail".into(), json!(decision.detail));
    reply.insert(
        "error".into(),
        json!(format!(
            "RoE refused egress to {}: {}",
            python_repr_str(host),
            decision.detail
        )),
    );
    reply
}

/// Why a gated request gave no response.
#[derive(Debug)]
pub(crate) enum GateError {
    /// The RoE refused this host.
    Refused(String, Decision),
    /// The request failed; Python's `httpx.HTTPError`.
    Http(HttpError),
    /// An error that the Python tools do not handle.
    Raised(Fail),
}

/// Sends a GET and follows redirects itself, checking each host before it is
/// contacted. `request.url` is replaced on every hop.
pub(crate) async fn gated_get(
    host: &dyn ProbeHost,
    request: &HttpRequest,
    rules: &RoeRules,
) -> Result<HttpResponse, GateError> {
    let malformed = |_| {
        GateError::Refused(
            String::new(),
            Decision::refuse("INVALID_TARGET", "malformed redirect URL"),
        )
    };
    let mut current = request.url.clone();
    for _ in 0..=MAX_REDIRECTS {
        let name = SplitUrl::parse(&current).map_err(malformed)?.hostname();
        let decision = rules.evaluate(&name);
        if !decision.allow {
            return Err(GateError::Refused(name, decision));
        }
        let url = httpx_url(&current)
            .map_err(|error| GateError::Raised(python_error("InvalidURL", error)))?;
        check_contacted_host(&url, &name, rules)?;
        let hop = HttpRequest {
            url,
            ..request.clone()
        };
        let response = send(host, hop).await.map_err(|error| match error.kind {
            "InvalidURL" => GateError::Raised(python_error("InvalidURL", error.message)),
            _ => GateError::Http(error),
        })?;
        let location = response.header("location").unwrap_or("");
        if !matches!(response.status, 301 | 302 | 303 | 307 | 308) || location.is_empty() {
            return Ok(response);
        }
        current = url_join(&current, location).map_err(malformed)?;
    }
    Err(GateError::Http(HttpError {
        kind: "TooManyRedirects",
        message: format!(
            "exceeded {MAX_REDIRECTS} redirects for {}",
            python_repr_str(&request.url)
        ),
    }))
}

/// The HTTP client's URL parser may read another host out of `url` than the
/// RoE check did, for example a decimal IPv4 address. That host must pass too.
fn check_contacted_host(url: &str, checked: &str, rules: &RoeRules) -> Result<(), GateError> {
    let Ok(parsed) = Url::parse(url) else {
        return Ok(()); // The client parses it the same way and does not connect.
    };
    let contacted = parsed.host_str().unwrap_or("");
    let contacted = contacted.trim_start_matches('[').trim_end_matches(']');
    let same_address =
        parse_address(contacted).is_some_and(|address| parse_address(checked) == Some(address));
    let unicode = url::quirks::domain_to_unicode(contacted);
    if contacted == checked || same_address || unicode == checked {
        return Ok(());
    }
    let decision = rules.evaluate(contacted);
    if decision.allow {
        Ok(())
    } else {
        Err(GateError::Refused(contacted.into(), decision))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::research::recon_replay::{RecordedHost, each_unit};

    const UNITS: &str = include_str!("../../fixtures/parity-units/recon_text.json");

    #[test]
    fn decisions_match_recorded_python_calls() {
        each_unit(UNITS, "evaluate_target", |args, expected| {
            let decision = RoeRules::from_document(&args[0]).evaluate(args[1].as_str().unwrap());
            let actual = json!([decision.allow, decision.code, decision.detail]);
            assert_eq!(actual, *expected, "{} {}", args[0], args[1]);
        });
    }

    #[test]
    fn rules_come_from_the_plan_directory_then_the_workspace() {
        let root = tempfile::tempdir().unwrap();
        let rules = |case: Value, workspace: Option<&Path>| {
            RoeRules::load(&*RecordedHost::new(&case, root.path()), workspace)
        };
        let roe = |host: &str| json!({"machine_enforcement": {"in_scope": [host]}}).to_string();
        std::fs::create_dir(root.path().join("plan")).unwrap();
        std::fs::write(root.path().join("plan/roe.json"), roe("workspace.test")).unwrap();
        std::fs::write(root.path().join("roe.json"), roe("plan.test")).unwrap();

        assert!(!rules(json!({}), None).evaluate("workspace.test").allow);
        let bound = rules(json!({}), Some(root.path()));
        assert!(bound.evaluate("workspace.test").allow);
        let plan = json!({"env": {"DECEPTICON_PLAN_DIR": "<workspace>"}});
        let plan = rules(plan, Some(root.path()));
        assert!(plan.evaluate("plan.test").allow);
        assert!(!plan.evaluate("workspace.test").allow);
    }

    async fn fetch(url: &str, http: Value) -> (Result<HttpResponse, GateError>, Value) {
        let host = RecordedHost::new(&json!({"http": http}), Path::new("/"));
        let rules = RoeRules::from_document(&json!({"machine_enforcement": {
            "in_scope": ["a.test", "b.test", "*"],
            "out_of_scope": ["127.0.0.1", "evil.test"],
        }}));
        let reply = gated_get(&*host, &HttpRequest::new("GET", url, 1.0), &rules).await;
        (reply, host.sent())
    }

    #[tokio::test]
    async fn every_redirect_is_checked_before_it_is_followed() {
        let to = |location: &str| json!({"status": 302, "headers": {"Location": location}});
        let (reply, sent) = fetch(
            "http://a.test/",
            json!({"GET http://a.test/": to("//evil.test/x")}),
        )
        .await;
        let refused = matches!(reply, Err(GateError::Refused(host, decision))
            if host == "evil.test" && decision.code == "OUT_OF_SCOPE");
        assert!(refused);
        assert_eq!(sent.as_array().unwrap().len(), 1);

        let (reply, sent) = fetch("http://a.test/", json!({"GET http://a.test/": to("/")})).await;
        assert!(matches!(reply, Err(GateError::Http(error)) if error.kind == "TooManyRedirects"));
        assert_eq!(sent.as_array().unwrap().len(), MAX_REDIRECTS + 1);
    }

    #[tokio::test]
    async fn a_host_the_client_reads_differently_is_checked_too() {
        let (reply, sent) = fetch("http://2130706433/", json!({})).await;
        assert!(matches!(reply, Err(GateError::Refused(..))), "{reply:?}");
        assert_eq!(sent, json!([]));
    }
}
