//! Run webhooks (`quantum-agent.json` `webhooks`, `QUANTUM_AGENT_WEBHOOKS`): the URL is checked when a run
//! or cron is created, and the finished run is POSTed to it with retries — as the reference's
//! `langgraph_api.webhook` / `lc_security.policy`:
//!
//! - `url.max_url_length` (4096; 2048 when a `url` block is given), `url.require_https` (false;
//!   true with a `url` block), `url.allowed_ports` (443/80 when the URL has no port),
//!   `url.allowed_domains` (exact names or `*.domain`, subdomains only), `url.disable_loopback`
//!   (true: relative URLs, `localhost`, 127/8, ::1 refused), `url.disable_private_ips`
//!   (10/8, 172.16/12, 192.168/16, 100.64/10, fc00::/7).
//! - Always refused: link-local, "this network", documentation/benchmark/reserved ranges,
//!   multicast, broadcast, IPv4-mapped/compatible and NAT64 IPv6, cloud metadata endpoints and
//!   names, `*.svc.cluster.local`. Hosts listed exactly in `allowed_domains` skip these checks.
//! - Relative URLs (allowed with `disable_loopback: false`) call this server itself, bypassing
//!   custom auth (the reference's in-process `/noauth` transport).
//! - `headers` (values may use `${{ env.VAR }}`, `VAR` starting with `env_prefix`, default
//!   `LG_WEBHOOK_`), `allowed_fields` (payload keys kept).
//! - Delivery: up to 3 attempts with exponential backoff and jitter (1 s, 2 s, … + up to 1 s),
//!   retrying timeouts, connection errors, 5xx and 429; connect timeout 5 s, request 30 s;
//!   redirects followed (at most 5). Failures are logged, never fail the run.

use std::net::IpAddr;
use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::error::ApiError;

/// The webhook policy (`webhooks` config).
#[derive(Clone, Debug)]
pub struct WebhookPolicy {
    /// `url.disable_loopback: false`.
    pub allow_loopback: bool,
    pub disabled: bool,
    pub require_https: bool,
    pub max_url_length: usize,
    pub allowed_domains: Vec<String>,
    pub allowed_ports: Vec<u16>,
    pub disable_private_ips: bool,
    /// Rendered headers sent with every webhook.
    pub headers: Vec<(String, String)>,
    /// Payload keys kept (`allowed_fields`); all when empty.
    pub allowed_fields: Vec<String>,
    /// The loopback secret relative webhooks carry (they skip custom auth, as the reference's
    /// in-process transport does).
    pub loopback_secret: String,
}

impl Default for WebhookPolicy {
    fn default() -> Self {
        WebhookPolicy {
            allow_loopback: false,
            disabled: false,
            require_https: false,
            max_url_length: 4096,
            allowed_domains: Vec::new(),
            allowed_ports: Vec::new(),
            disable_private_ips: false,
            headers: Vec::new(),
            allowed_fields: Vec::new(),
            loopback_secret: uuid::Uuid::new_v4().simple().to_string(),
        }
    }
}

/// Header of loopback webhook calls (with [`WebhookPolicy::loopback_secret`]).
pub const LOOPBACK_HEADER: &str = "x-quantum-agent-loopback";

const VALID_FIELDS: [&str; 14] = [
    "run_id", "thread_id", "assistant_id", "created_at", "updated_at", "metadata", "kwargs", "multitask_strategy", "status", "run_started_at",
    "run_ended_at", "webhook_sent_at", "values", "error",
];

impl WebhookPolicy {
    /// Parse `webhooks` (`webhooks_validator`; header templates rendered from the environment).
    pub fn from_json(cfg: &Value) -> Result<Self, String> {
        let mut p = WebhookPolicy::default();
        let Some(o) = cfg.as_object() else { return Err("`webhooks` must be an object".into()) };
        if let Some(af) = o.get("allowed_fields").filter(|v| !v.is_null()) {
            let list = af.as_array().ok_or_else(|| format!("webhooks.allowed_fields must be a list of strings. Got: {}", json_type(af)))?;
            for f in list {
                let s = f.as_str().ok_or_else(|| format!("webhooks.allowed_fields must contain only strings. Got: {}", json_type(f)))?;
                if !VALID_FIELDS.contains(&s) {
                    let mut v: Vec<&str> = VALID_FIELDS.to_vec();
                    v.sort();
                    let list = v.iter().map(|x| format!("'{x}'")).collect::<Vec<_>>().join(", ");
                    return Err(format!("webhooks.allowed_fields contains invalid field '{s}'. Valid fields are: [{list}]"));
                }
                p.allowed_fields.push(s.to_string());
            }
        }
        if let Some(h) = o.get("headers").and_then(Value::as_object).filter(|h| !h.is_empty()) {
            let prefix = match o.get("env_prefix") {
                Some(Value::Null) => return Err("webhook headers: Invalid null env_prefix".into()),
                Some(v) => v.as_str().unwrap_or("LG_WEBHOOK_").to_string(),
                None => "LG_WEBHOOK_".to_string(),
            };
            for (k, v) in h {
                let s = v.as_str().ok_or_else(|| format!("Webhook header values must be strings. Got: {v}"))?;
                p.headers.push((k.clone(), render_template(s, &prefix)?));
            }
        }
        if let Some(u) = o.get("url").and_then(Value::as_object).filter(|u| !u.is_empty()) {
            if let Some(d) = u.get("allowed_domains") {
                let doms: Vec<String> = d.as_array().map(|a| a.iter().filter_map(|x| x.as_str().filter(|s| !s.is_empty()).map(String::from)).collect()).unwrap_or_default();
                if d.as_array().is_none_or(|a| a.len() != doms.len()) {
                    return Err(format!("webhooks.url.allowed_domains must be a list of non-empty strings. Got: {d}"));
                }
                if doms.iter().any(|x| x.contains('*') && !x.starts_with("*.")) {
                    return Err(format!("webhooks.url.allowed_domains wildcard can only be used as a prefix, in the form '*.domain'. Got: {d}"));
                }
                p.allowed_domains = doms.iter().map(|x| x.trim().to_lowercase()).collect();
            }
            p.require_https = u.get("require_https").and_then(Value::as_bool).unwrap_or(true);
            p.max_url_length = u.get("max_url_length").and_then(Value::as_u64).unwrap_or(2048) as usize;
            p.allow_loopback = !u.get("disable_loopback").and_then(Value::as_bool).unwrap_or(true);
            p.disable_private_ips = u.get("disable_private_ips").and_then(Value::as_bool).unwrap_or(false);
            p.allowed_ports = u.get("allowed_ports").and_then(Value::as_array).map(|a| a.iter().filter_map(|x| x.as_u64().map(|n| n as u16)).collect()).unwrap_or_default();
        }
        Ok(p)
    }

    fn exact_hosts(&self) -> impl Iterator<Item = &str> {
        self.allowed_domains.iter().filter(|d| !d.starts_with("*.")).map(String::as_str)
    }

    fn wildcard_match(&self, host: &str) -> bool {
        self.allowed_domains.iter().filter_map(|d| d.strip_prefix("*.")).any(|base| host.ends_with(&format!(".{base}")))
    }
}

fn json_type(v: &Value) -> &'static str {
    match v {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(_) => "int",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

/// `${{ env.VAR }}` templates of a header value.
fn render_template(s: &str, prefix: &str) -> Result<String, String> {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find("${{") {
        let Some(j) = rest[i..].find("}}") else { break };
        out.push_str(&rest[..i]);
        let expr = rest[i + 3..i + j].trim();
        let example = format!("{{{{ env.{prefix}FOO_BAR }}}}");
        let Some(var) = expr.strip_prefix("env.") else {
            return Err(format!("webhook headers: only env.VAR references are allowed (e.g. {example})"));
        };
        if var.is_empty() || var.contains('.') {
            return Err(format!("webhook headers: invalid env reference '{var}'. Use env.VAR with no dots (e.g. {example})"));
        }
        if !prefix.is_empty() && !var.starts_with(prefix) {
            return Err(format!("webhook headers: environment variable name '{var}' must start with the configured env_prefix '{prefix}'"));
        }
        let val = std::env::var(var).map_err(|_| format!("webhook headers: missing required environment variable '{var}'"))?;
        out.push_str(&val);
        rest = &rest[i + j + 2..];
    }
    out.push_str(rest);
    Ok(out)
}

const LOOPBACK_RELATIVE: &str = "Loopback webhooks (relative URLs and localhost) are disabled by default. They bypass \
authentication via the in-process ASGI transport and can be abused to invoke internal routes as an unauthenticated caller. \
Set webhooks.url.disable_loopback to false (in quantum-agent.json or via QUANTUM_AGENT_WEBHOOKS) to opt back in — only do so when \
you control the mounted routes.";

const METADATA_IPS: [&str; 4] = ["169.254.169.254", "169.254.170.2", "100.100.100.200", "fd00:ec2::254"];
const METADATA_HOSTS: [&str; 4] = ["metadata.google.internal", "metadata.amazonaws.com", "metadata", "instance-data"];
const LOCALHOST_NAMES: [&str; 3] = ["localhost", "localhost.localdomain", "host.docker.internal"];

fn v4_in(ip: std::net::Ipv4Addr, net: [u8; 4], bits: u32) -> bool {
    let mask = if bits == 0 { 0 } else { u32::MAX << (32 - bits) };
    (u32::from(ip) & mask) == (u32::from_be_bytes(net) & mask)
}

fn v6_in(ip: std::net::Ipv6Addr, net: std::net::Ipv6Addr, bits: u32) -> bool {
    let mask = if bits == 0 { 0 } else { u128::MAX << (128 - bits) };
    (u128::from(ip) & mask) == (u128::from(net) & mask)
}

/// `_ip_in_blocked_networks` / `validate_resolved_ip`.
fn blocked(ip: IpAddr, p: &WebhookPolicy) -> Option<&'static str> {
    match ip {
        IpAddr::V4(v) => {
            let always = [
                ([169, 254, 0, 0], 16),
                ([0, 0, 0, 0], 8),
                ([192, 0, 0, 0], 24),
                ([192, 0, 2, 0], 24),
                ([198, 18, 0, 0], 15),
                ([198, 51, 100, 0], 24),
                ([203, 0, 113, 0], 24),
                ([224, 0, 0, 0], 4),
                ([240, 0, 0, 0], 4),
                ([255, 255, 255, 255], 32),
            ];
            if always.iter().any(|(n, b)| v4_in(v, *n, *b)) {
                return Some("blocked IP range");
            }
            if !p.allow_loopback && v4_in(v, [127, 0, 0, 0], 8) {
                return Some("loopback IP range");
            }
            if p.disable_private_ips && [([10, 0, 0, 0], 8), ([172, 16, 0, 0], 12), ([192, 168, 0, 0], 16), ([100, 64, 0, 0], 10)].iter().any(|(n, b)| v4_in(v, *n, *b)) {
                return Some("private IP range");
            }
        }
        IpAddr::V6(v) => {
            let n = |s: &str| s.parse::<std::net::Ipv6Addr>().expect("literal");
            let always = [("fe80::", 10), ("ff00::", 8), ("::ffff:0:0", 96), ("::", 96), ("64:ff9b::", 96), ("64:ff9b:1::", 48)];
            // `::1` lies in `::/96` (IPv4-compatible), so the reference refuses it as a blocked
            // range even when loopback is allowed
            if always.iter().any(|(net, b)| v6_in(v, n(net), *b)) {
                return Some("blocked IP range");
            }
            if p.disable_private_ips && v6_in(v, n("fc00::"), 7) {
                return Some("private IP range");
            }
        }
    }
    if METADATA_IPS.contains(&ip.to_string().as_str()) {
        return Some("cloud metadata endpoint");
    }
    None
}

/// Validate a webhook URL as the reference does on ingestion (`validate_webhook_url_or_raise`).
pub async fn validate(url: &str, p: &WebhookPolicy) -> Result<(), ApiError> {
    if url.len() > p.max_url_length {
        return Err(ApiError::unprocessable("Webhook URL too long"));
    }
    if url.starts_with('/') {
        return if p.allow_loopback { Ok(()) } else { Err(ApiError::unprocessable(LOOPBACK_RELATIVE)) };
    }
    let parsed = url::Url::parse(url).ok();
    let scheme = parsed.as_ref().map(|u| u.scheme().to_ascii_lowercase()).unwrap_or_default();
    if p.require_https && scheme != "https" {
        return Err(ApiError::unprocessable("Webhook must use https"));
    }
    if !p.allowed_ports.is_empty() {
        let port = parsed.as_ref().and_then(|u| u.port()).unwrap_or(if scheme == "https" { 443 } else { 80 });
        if !p.allowed_ports.contains(&port) {
            return Err(ApiError::unprocessable(format!("Webhook port {port} not allowed")));
        }
    }
    let host = parsed.as_ref().and_then(|u| u.host_str()).unwrap_or_default().trim_matches(['[', ']']).to_lowercase();
    if host.is_empty() {
        return Err(ApiError::unprocessable(format!("Invalid webhook hostname '{host}'")));
    }
    let exact = p.exact_hosts().any(|h| h == host);
    if !p.allowed_domains.is_empty() && !exact && !p.wildcard_match(&host) {
        return Err(ApiError::unprocessable("Webhook domain not allowed"));
    }
    let block = |reason: &str| Err(ApiError::unprocessable(format!("Webhook host blocked: {reason}")));
    if !matches!(scheme.as_str(), "http" | "https") {
        return block(&format!("scheme '{scheme}' not allowed"));
    }
    // allowed hosts (exact, or matched by a wildcard) skip the SSRF checks
    if exact || p.wildcard_match(&host) {
        return Ok(());
    }
    if !p.allow_loopback && LOCALHOST_NAMES.contains(&host.as_str()) {
        return block("localhost address");
    }
    if METADATA_HOSTS.contains(&host.as_str()) {
        return block("cloud metadata endpoint");
    }
    if host.ends_with(".svc.cluster.local") {
        return block("Kubernetes internal DNS");
    }
    if p.allow_loopback && LOCALHOST_NAMES.contains(&host.as_str()) {
        return Ok(());
    }
    let port = parsed.as_ref().and_then(|u| u.port_or_known_default()).unwrap_or(80);
    let addrs: Vec<IpAddr> = match host.parse::<IpAddr>() {
        Ok(ip) => vec![ip],
        Err(_) => match tokio::net::lookup_host((host.as_str(), port)).await {
            Ok(it) => it.map(|a| a.ip()).collect(),
            Err(_) => return block("DNS resolution failed"),
        },
    };
    for ip in addrs {
        if let Some(reason) = blocked(ip, p) {
            return block(reason);
        }
    }
    Ok(())
}

/// The body POSTed when a run finishes: the run, its timing, the final values and any error.
pub fn payload(run: Value, status: &str, started: &str, ended: &str, values: Option<Value>, error: Option<Value>) -> Value {
    let mut m: Map<String, Value> = run.as_object().cloned().unwrap_or_default();
    m.insert("status".into(), json!(status));
    m.insert("run_started_at".into(), json!(started));
    m.insert("run_ended_at".into(), json!(ended));
    m.insert("webhook_sent_at".into(), json!(crate::model::now()));
    m.insert("values".into(), values.unwrap_or(Value::Null));
    if let Some(e) = error {
        m.insert("error".into(), e);
    }
    Value::Object(m)
}

/// The webhook client: connect timeout 5 s, request 30 s, at most 5 redirects.
pub fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent(concat!("quantum-agent-api/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::limited(5))
        .build()
        .unwrap_or_default()
}

/// `wait_exponential_jitter()` before retry `n` (1-based): `2^(n-1)` s plus up to 1 s.
fn backoff(n: u32) -> Duration {
    let jitter = (uuid::Uuid::new_v4().as_u128() % 1000) as u64;
    Duration::from_millis((1000u64 << (n - 1).min(6)).min(60_000) + jitter)
}

/// POST the finished run to its webhook (re-validated, filtered by `allowed_fields`, with the
/// configured headers), retrying transient failures; errors are logged, never fail the run.
pub async fn send(client: &reqwest::Client, own: Option<&quantum_agent_sdk::LoopbackService>, p: &WebhookPolicy, url: &str, body: &Value) {
    if p.disabled {
        tracing::info!(webhook = %url, "Webhooks disabled, skipping webhook call");
        return;
    }
    if let Err(e) = validate(url, p).await {
        tracing::warn!(webhook = %url, error = %e.detail, "webhook refused at delivery");
        return;
    }
    let body = if p.allowed_fields.is_empty() {
        body.clone()
    } else {
        Value::Object(body.as_object().into_iter().flatten().filter(|(k, _)| p.allowed_fields.contains(k)).map(|(k, v)| (k.clone(), v.clone())).collect())
    };
    // a relative URL calls this server's own router in process (upstream's
    // `get_loopback_client()`), which a shutdown's closed listener does not stop
    let in_process = if url.starts_with('/') {
        let Some(svc) = own else {
            tracing::warn!(webhook = %url, "relative webhook but this server's own router is not known");
            return;
        };
        // encoded as a client would send it (`/hook?note=a b` → `a%20b`)
        let Ok(parsed) = url::Url::parse("http://localhost").and_then(|b| b.join(url)) else {
            tracing::warn!(webhook = %url, "relative webhook is not a valid path");
            return;
        };
        let path = parsed.query().map_or_else(|| parsed.path().to_string(), |q| format!("{}?{q}", parsed.path()));
        Some((svc, path))
    } else {
        None
    };
    let text = crate::jsonfmt::dumps(&body);
    for attempt in 1..=3u32 {
        let sent = match &in_process {
            Some((svc, path)) => {
                let mut req = axum::http::Request::post(path.as_str()).header(reqwest::header::CONTENT_TYPE, "application/json");
                for (k, v) in &p.headers {
                    req = req.header(k, v);
                }
                match req.body(bytes::Bytes::from(text.clone())) {
                    // the request timeout of `client()`
                    Ok(req) => match tokio::time::timeout(Duration::from_secs(30), svc(req)).await {
                        Ok(r) => r.map(|r| r.status()).map_err(|e| (e, false)),
                        Err(_) => Err(("timed out".to_string(), true)),
                    },
                    Err(e) => Err((e.to_string(), false)),
                }
            }
            None => {
                let mut req = client.post(url).header(reqwest::header::CONTENT_TYPE, "application/json").body(text.clone());
                for (k, v) in &p.headers {
                    req = req.header(k, v);
                }
                req.send().await.map(|r| r.status()).map_err(|e| {
                    let retriable = e.is_timeout() || e.is_connect() || e.is_request();
                    (e.to_string(), retriable)
                })
            }
        };
        let retriable = match sent {
            Ok(s) if s.is_success() || s.is_redirection() => {
                tracing::info!(webhook = %url, run_id = %body["run_id"], attempt, "webhook called");
                return;
            }
            Ok(s) => {
                tracing::warn!(webhook = %url, run_id = %body["run_id"], status = %s, attempt, "webhook failed");
                s.is_server_error() || s == reqwest::StatusCode::TOO_MANY_REQUESTS
            }
            Err((e, retriable)) => {
                tracing::warn!(webhook = %url, run_id = %body["run_id"], error = %e, attempt, "webhook failed");
                retriable
            }
        };
        if !retriable || attempt == 3 {
            return;
        }
        tokio::time::sleep(backoff(attempt)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn policy() {
        let p = WebhookPolicy::from_json(&json!({"url": {"allowed_domains": ["example.com", "*.corp.io"], "allowed_ports": [443]}})).unwrap();
        assert!(p.require_https);
        assert_eq!(validate("http://example.com/x", &p).await.unwrap_err().detail, "Webhook must use https");
        assert_eq!(validate("https://example.com:8443/x", &p).await.unwrap_err().detail, "Webhook port 8443 not allowed");
        assert_eq!(validate("https://other.com/x", &p).await.unwrap_err().detail, "Webhook domain not allowed");
        assert_eq!(validate("https://corp.io/x", &p).await.unwrap_err().detail, "Webhook domain not allowed");
        assert!(validate("https://example.com/x", &p).await.is_ok());
        assert!(validate("https://a.corp.io/x", &p).await.is_ok());
        let d = WebhookPolicy::default();
        assert_eq!(validate("http://127.0.0.1/x", &d).await.unwrap_err().detail, "Webhook host blocked: loopback IP range");
        assert_eq!(validate("http://localhost/x", &d).await.unwrap_err().detail, "Webhook host blocked: localhost address");
        assert_eq!(validate("http://169.254.169.254/x", &d).await.unwrap_err().detail, "Webhook host blocked: blocked IP range");
        assert_eq!(validate("http://100.100.100.200/x", &d).await.unwrap_err().detail, "Webhook host blocked: cloud metadata endpoint");
        assert_eq!(validate("http://x.svc.cluster.local/x", &d).await.unwrap_err().detail, "Webhook host blocked: Kubernetes internal DNS");
        assert!(validate("http://10.1.2.3/x", &d).await.is_ok());
        let pr = WebhookPolicy::from_json(&json!({"url": {"disable_private_ips": true, "require_https": false}})).unwrap();
        assert_eq!(validate("http://10.1.2.3/x", &pr).await.unwrap_err().detail, "Webhook host blocked: private IP range");
        assert!(validate("/hook", &d).await.is_err());
        assert!(WebhookPolicy::from_json(&json!({"url": {"allowed_domains": ["a*.com"]}})).is_err());
        assert!(WebhookPolicy::from_json(&json!({"allowed_fields": ["nope"]})).unwrap_err().contains("invalid field 'nope'"));
    }

    #[test]
    fn header_templates() {
        let path = std::env::var("PATH").unwrap();
        assert_eq!(render_template("p=${{ env.PATH }};", "").unwrap(), format!("p={path};"));
        assert!(render_template("${{ env.HOME }}", "LG_WEBHOOK_").unwrap_err().contains("must start with"));
        assert!(render_template("${{ secret.X }}", "LG_WEBHOOK_").unwrap_err().contains("only env.VAR"));
        assert!(render_template("${{ env.LG_WEBHOOK_MISSING_X }}", "LG_WEBHOOK_").unwrap_err().contains("missing required"));
    }
}
