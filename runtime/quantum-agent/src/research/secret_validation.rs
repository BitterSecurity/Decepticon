//! Leaked credentials in any text, with confidence levels from live probes.
//!
//! Replies show only the first and last four characters of a secret.

use std::collections::HashMap;
use std::sync::LazyLock;

use hmac::{Hmac, Mac};
use quantum_agent_harness::backends::Fut;
use quantum_agent_harness::prelude::{Fail, ToolRef};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::probe_host::{HttpRequest, HttpResponse, ProbeCall, ProbeHost, probe_tool, send};
use super::python_text::{get_or, prefix, regex, reprint_numbers, search};
use super::roe_gate::RoeRules;
use super::secret_promotion::promote_tool;
use super::secret_scanner::{
    MAX_PROBES, SECRET_PATTERNS, SecretPattern, basic_auth, compile, find_secrets, is_live,
    probe_request,
};
use crate::python_tool::{pretty, text_arg, truthy};

const TIMEOUT: f64 = 10.0;
const STS_HOST: &str = "sts.amazonaws.com";
const STS_QUERY: &str = "Action=GetCallerIdentity&Version=2011-06-15";

static EXTENDED_PATTERNS: LazyLock<Vec<SecretPattern>> = LazyLock::new(|| {
    compile(&[
        (
            "azure_client_secret",
            r#"(?i)(?:client_secret|AZURE)[^\n]{0,30}?['\"]([A-Za-z0-9_~.\-]{34})['\"]"#,
        ),
        ("gcp_service_account", r#""type"\s*:\s*"service_account""#),
        (
            "twilio_auth_token",
            r"(?i)(?:TWILIO)[^\n]{0,30}?([0-9a-f]{32})\b",
        ),
        ("mailgun_api_key", r"key-[a-z0-9]{32}"),
        (
            "datadog_api_key",
            r"(?i)(?:DD_API_KEY|DATADOG)[^\n]{0,30}?([0-9a-f]{32})\b",
        ),
        (
            "cloudflare_api_token",
            r"(?i)(?:CF_|CLOUDFLARE)[^\n]{0,30}?([A-Za-z0-9_\-]{40})\b",
        ),
        ("digitalocean_pat", r"dop_v1_[a-f0-9]{64}"),
        (
            "heroku_api_key",
            r"(?i)(?:HEROKU)[^\n]{0,30}?([a-f0-9]{8}-[a-f0-9]{4}-[a-f0-9]{4}-[a-f0-9]{4}-[a-f0-9]{12})",
        ),
        ("npm_token", r"npm_[A-Za-z0-9]{36}"),
        ("pypi_token", r"pypi-[A-Za-z0-9_\-]{100,}"),
        ("docker_hub_token", r"dckr_pat_[A-Za-z0-9_\-]{26,}"),
    ])
});

fn all_patterns() -> impl Iterator<Item = &'static SecretPattern> + Clone {
    SECRET_PATTERNS.iter().chain(EXTENDED_PATTERNS.iter())
}

#[derive(Clone, Copy)]
enum Confidence {
    PatternMatch,
    SyntaxValid,
    LiveConfirmed,
    AdminConfirmed,
    Dead,
}

impl Confidence {
    fn name(self) -> &'static str {
        match self {
            Self::PatternMatch => "pattern_match",
            Self::SyntaxValid => "syntax_valid",
            Self::LiveConfirmed => "live_confirmed",
            Self::AdminConfirmed => "admin_confirmed",
            Self::Dead => "dead",
        }
    }

    fn status(self) -> &'static str {
        match self {
            Self::LiveConfirmed | Self::AdminConfirmed => "live",
            Self::Dead => "dead",
            Self::PatternMatch | Self::SyntaxValid => "unvalidated",
        }
    }
}

/// A confidence level and what the issuer said about the credential's scope.
type Verdict = (Confidence, Value);

fn verdict(confidence: Confidence) -> Verdict {
    (confidence, json!({}))
}

/// Follows redirects, unlike the probes of `scan_secrets`.
fn with_limits(request: HttpRequest) -> HttpRequest {
    HttpRequest {
        follow_redirects: true,
        connect_timeout: TIMEOUT,
        read_timeout: TIMEOUT,
        ..request
    }
    .header("user-agent", "Mozilla/5.0")
}

fn sign(key: &[u8], message: &str) -> Vec<u8> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC takes a key of any length");
    mac.update(message.as_bytes());
    mac.finalize().into_bytes().to_vec()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// STS GetCallerIdentity, signed with AWS signature version 4.
fn sts_request(host: &dyn ProbeHost, access_key: &str, secret_key: &str) -> HttpRequest {
    let now = host.now();
    let day = now.format("%Y%m%d").to_string();
    let time = now.format("%Y%m%dT%H%M%SZ").to_string();
    let empty_hash = hex(&Sha256::digest(b""));
    let canonical = format!(
        "GET\n/\n{STS_QUERY}\nhost:{STS_HOST}\nx-amz-date:{time}\n\nhost;x-amz-date\n{empty_hash}"
    );
    let scope = format!("{day}/us-east-1/sts/aws4_request");
    let to_sign = format!(
        "AWS4-HMAC-SHA256\n{time}\n{scope}\n{}",
        hex(&Sha256::digest(canonical.as_bytes()))
    );
    let mut key = format!("AWS4{secret_key}").into_bytes();
    for part in [day.as_str(), "us-east-1", "sts", "aws4_request"] {
        key = sign(&key, part);
    }
    let signature = hex(&sign(&key, &to_sign));
    HttpRequest::new("GET", format!("https://{STS_HOST}/?{STS_QUERY}"), TIMEOUT)
        .header("x-amz-date", time)
        .header(
            "authorization",
            format!(
                "AWS4-HMAC-SHA256 Credential={access_key}/{scope}, SignedHeaders=host;x-amz-date, Signature={signature}"
            ),
        )
}

fn sts_verdict(response: &HttpResponse) -> Result<Verdict, Fail> {
    static TAGS: LazyLock<[SecretPattern; 3]> = LazyLock::new(|| {
        [
            ("account", regex("<Account>(.*?)</Account>")),
            ("arn", regex("<Arn>(.*?)</Arn>")),
            ("userid", regex("<UserId>(.*?)</UserId>")),
        ]
    });
    if response.status != 200 {
        return Ok(verdict(Confidence::Dead));
    }
    let body = response.text();
    let mut scope = Map::new();
    for (name, tag) in TAGS.iter() {
        if let Some(value) = search(tag, &body)?.and_then(|found| found.get(1)) {
            scope.insert((*name).into(), json!(value.as_str()));
        }
    }
    let arn = scope.get("arn").and_then(Value::as_str).unwrap_or("");
    let confidence = if arn.contains(":root") || arn.contains("AdministratorAccess") {
        Confidence::AdminConfirmed
    } else {
        Confidence::LiveConfirmed
    };
    Ok((confidence, Value::Object(scope)))
}

/// `KEY_ID:SECRET` is tried against STS. A key id alone cannot be signed with,
/// so only its form is checked.
async fn probe_aws(host: &dyn ProbeHost, secret: &str) -> Result<Verdict, Fail> {
    static KEY_ID: LazyLock<fancy_regex::Regex> = LazyLock::new(|| {
        regex(r"\A(?:A3T[A-Z0-9]|AKIA|AGPA|AIDA|AROA|AIPA|ANPA|ANVA|ASIA)[A-Z0-9]{16}$")
    });
    let Some((access_key, secret_key)) = secret.split_once(':') else {
        let valid = search(&KEY_ID, secret)?.is_some();
        return Ok(verdict(if valid {
            Confidence::SyntaxValid
        } else {
            Confidence::PatternMatch
        }));
    };
    let request = with_limits(sts_request(host, access_key, secret_key));
    match send(host, request).await {
        Ok(response) => sts_verdict(&response),
        Err(_) => Ok(verdict(Confidence::SyntaxValid)),
    }
}

/// The request for a type whose issuer describes the account behind a secret.
fn scoped_request(pattern: &str, secret: &str) -> Option<HttpRequest> {
    let bearer = format!("Bearer {secret}");
    let get = |url: &str, credentials: String| {
        HttpRequest::new("GET", url, TIMEOUT).header("authorization", credentials)
    };
    Some(match pattern {
        "twilio_auth_token" => get(
            "https://api.twilio.com/2010-04-01/Accounts.json",
            basic_auth("", secret),
        ),
        "mailgun_api_key" => get(
            "https://api.mailgun.net/v3/domains",
            basic_auth("api", secret),
        ),
        "digitalocean_pat" => get("https://api.digitalocean.com/v2/account", bearer),
        "npm_token" => get("https://registry.npmjs.org/-/npm/v1/user", bearer),
        "heroku_api_key" => get("https://api.heroku.com/account", bearer)
            .header("accept", "application/vnd.heroku+json; version=3"),
        _ => return None,
    })
}

/// What the issuer says about the account, or `None` when the answer does not
/// have the shape that the Python code can read.
fn read_scope(pattern: &str, response: &HttpResponse) -> Option<Value> {
    let mut body = response.json().ok()?;
    reprint_numbers(&mut body);
    let body = body.as_object()?;
    let field = |map: &Map<String, Value>, key: &str| get_or(map, key, json!(""));
    Some(match pattern {
        "twilio_auth_token" => match body.get("accounts").filter(|accounts| truthy(accounts)) {
            None => json!({}),
            Some(accounts) => {
                let account = accounts.as_array()?.first()?.as_object()?;
                json!({
                    "account_sid": field(account, "sid"),
                    "friendly_name": field(account, "friendly_name"),
                })
            }
        },
        "mailgun_api_key" => mailgun_scope(body.get("items").unwrap_or(&json!([])))?,
        "digitalocean_pat" => {
            let account = get_or(body, "account", json!({}));
            let account = account.as_object()?;
            json!({
                "email": field(account, "email"),
                "status": field(account, "status"),
                "droplet_limit": get_or(account, "droplet_limit", json!(0)),
            })
        }
        "npm_token" => json!({"name": field(body, "name")}),
        _ => json!({"email": field(body, "email"), "id": field(body, "id")}),
    })
}

fn mailgun_scope(items: &Value) -> Option<Value> {
    if matches!(items, Value::Array(_) | Value::Object(_) | Value::String(_)) && !truthy(items) {
        return Some(json!({"domain_count": 0}));
    }
    let items = items.as_array()?;
    let names: Option<Vec<_>> = items
        .iter()
        .take(5)
        .map(|item| Some(get_or(item.as_object()?, "name", json!(""))))
        .collect();
    Some(json!({"domain_count": items.len(), "domains": names?}))
}

fn has_probe(pattern: &str) -> bool {
    matches!(pattern, "aws_access_key_id" | "aws_secret_access_key")
        || scoped_request(pattern, "").is_some()
        || probe_request(pattern, "").is_some()
}

async fn classify(host: &dyn ProbeHost, pattern: &str, secret: &str) -> Result<Verdict, Fail> {
    if matches!(pattern, "aws_access_key_id" | "aws_secret_access_key") {
        return probe_aws(host, secret).await;
    }
    let scoped = scoped_request(pattern, secret);
    let has_scope = scoped.is_some();
    let Some(request) = scoped.or_else(|| probe_request(pattern, secret)) else {
        return Ok(verdict(Confidence::PatternMatch));
    };
    let Ok(response) = send(host, with_limits(request)).await else {
        return Ok(verdict(Confidence::PatternMatch));
    };
    if has_scope && response.status == 200 {
        return Ok(match read_scope(pattern, &response) {
            Some(scope) => (Confidence::LiveConfirmed, scope),
            None => verdict(Confidence::PatternMatch),
        });
    }
    Ok(verdict(match is_live(pattern, &response) {
        Some(true) => Confidence::LiveConfirmed,
        Some(false) => Confidence::Dead,
        None => Confidence::PatternMatch,
    }))
}

/// Probes need an engagement scope; without one a secret is only reported.
async fn check_secret(call: &ProbeCall, pattern: &str, secret: &str) -> Result<Verdict, Fail> {
    let rules = RoeRules::load(&*call.host, call.workspace.as_deref());
    if rules.authorizes_probes() {
        return classify(&*call.host, pattern, secret).await;
    }
    Ok((
        Confidence::PatternMatch,
        json!({"roe": "unconfigured; live probe skipped (fail-closed)"}),
    ))
}

fn redact(secret: &str) -> String {
    let length = secret.chars().count();
    let start = prefix(secret, 4);
    if length <= 12 {
        return format!("{start}****");
    }
    format!("{start}****{}", &secret[prefix(secret, length - 4).len()..])
}

async fn validate_secrets(call: &ProbeCall, args: &Map<String, Value>) -> Result<String, Fail> {
    let mut verdicts: HashMap<(&str, String), Verdict> = HashMap::new();
    let mut probes = 0;
    let mut secrets = Vec::new();
    for found in find_secrets(text_arg(args, "content", ""), all_patterns())? {
        let key = (found.pattern, found.secret);
        if !verdicts.contains_key(&key) {
            let probed = has_probe(key.0);
            let checked = if probed && probes >= MAX_PROBES {
                verdict(Confidence::PatternMatch)
            } else {
                probes += usize::from(probed);
                check_secret(call, key.0, &key.1).await?
            };
            verdicts.insert(key.clone(), checked);
        }
        let (confidence, scope) = &verdicts[&key];
        secrets.push(json!({
            "secret_redacted": redact(&key.1),
            "pattern": key.0,
            "line": found.line,
            "status": confidence.status(),
            "confidence": confidence.name(),
            "scope_info": scope,
        }));
    }
    Ok(pretty(&json!({
        "count": secrets.len(),
        "source": text_arg(args, "source_path", ""),
        "secrets": secrets,
    })))
}

fn detect_type(secret: &str) -> Result<&'static str, Fail> {
    for (name, pattern) in all_patterns() {
        if search(pattern, secret)?.is_some() {
            return Ok(name);
        }
    }
    Ok("unknown")
}

async fn validate_single_secret(
    call: &ProbeCall,
    args: &Map<String, Value>,
) -> Result<String, Fail> {
    let secret = text_arg(args, "secret", "");
    let kind = match text_arg(args, "secret_type", "") {
        "" => detect_type(secret)?,
        kind => kind,
    };
    let (confidence, scope) = check_secret(call, kind, secret).await?;
    Ok(pretty(&json!({
        "secret_redacted": redact(secret),
        "type": kind,
        "status": confidence.status(),
        "confidence": confidence.name(),
        "scope_info": scope,
    })))
}

fn call<'a>(
    name: &'a str,
    call: &'a ProbeCall,
    args: &'a Map<String, Value>,
) -> Fut<'a, Result<String, Fail>> {
    Box::pin(async move {
        match name {
            "validate_secrets" => validate_secrets(call, args).await,
            _ => validate_single_secret(call, args).await,
        }
    })
}

pub fn tools() -> Vec<ToolRef> {
    vec![
        probe_tool(
            "validate_secrets",
            "Scan arbitrary text for secrets with live validation and confidence scoring.\n\nWHEN TO USE: After fetching config files, .env files, terraform state,\nshell history, CI/CD configs, or any non-JavaScript text that may contain\nleaked credentials.  Unlike ``scan_secrets`` (JavaScript-only), this tool\nworks on ALL text content and provides richer confidence scoring.\n\nDetected types include everything from ``scan_secrets`` plus Azure client\nsecrets, GCP service account JSON, Twilio auth tokens, Mailgun/Datadog/\nCloudflare/DigitalOcean/Heroku/npm/PyPI/Docker Hub tokens.\n\nArgs:\n    content: Raw text content to scan for secrets.\n    source_path: Optional path/URL where the content was found (for context).\n\nReturns:\n    JSON string of the form::\n\n        {\n          \"count\": <int>,\n          \"source\": \"<path>\",\n          \"secrets\": [\n            {\n              \"secret_redacted\": \"<first4>****<last4>\",\n              \"pattern\": \"<type>\",\n              \"line\": <int>,\n              \"status\": \"live|dead|unvalidated\",\n              \"confidence\": \"<ConfidenceLevel>\",\n              \"scope_info\": {...}\n            },\n            ...\n          ]\n        }",
            &[("content", None), ("source_path", Some(""))],
            call,
        ),
        probe_tool(
            "validate_single_secret",
            "Validate a single secret value and report its liveness and scope.\n\nWHEN TO USE: When you already have a specific secret/credential and want\nto check whether it is still active, what scope it grants, and get a\nconfidence level.  Handles AWS keys, GitHub/GitLab tokens, Slack/Stripe/\nOpenAI/SendGrid keys, Twilio/Mailgun/DigitalOcean/npm/Heroku tokens, and\nmore.\n\nArgs:\n    secret: The raw secret value to validate.\n    secret_type: Optional type hint (e.g. ``github_token``,\n        ``aws_access_key_id``).  Auto-detected if omitted.\n\nReturns:\n    JSON string with ``secret_redacted``, ``type``, ``status``,\n    ``confidence``, and ``scope_info``.",
            &[("secret", None), ("secret_type", Some(""))],
            call,
        ),
        promote_tool(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::python_tool::parity;
    use crate::research::recon_replay as replay;

    const CASES: &str = include_str!("../../fixtures/parity-units/recon_secret_validation.json");

    #[tokio::test]
    async fn validations_match_recorded_python_calls() {
        replay::assert_tools_match(CASES, &tools()[..2], call).await;
    }

    #[tokio::test]
    async fn graph_call_without_a_scope_reports_a_masked_secret() {
        let secret = format!("npm_{}", "Ab1".repeat(12));
        let args = json!({"secret": secret});
        let reply = parity::invoke_in_graph(tools(), "validate_single_secret", args, None).await;
        assert!(!reply.contains(&secret), "{reply}");
        assert!(reply.contains("npm_****1Ab1"), "{reply}");
        assert!(reply.contains("live probe skipped"), "{reply}");
    }
}
