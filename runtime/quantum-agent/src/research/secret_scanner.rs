//! Leaked credentials in client-side JavaScript, with a liveness probe for the
//! types whose issuer can be asked.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use fancy_regex::Regex;
use quantum_agent_harness::backends::Fut;
use quantum_agent_harness::prelude::{Fail, ToolRef};
use serde_json::{Map, Value, json};

use super::probe_host::{HttpRequest, HttpResponse, ProbeCall, ProbeHost, probe_tool, send};
use super::python_text::{regex, regex_error, split_lines};
use super::roe_gate::RoeRules;
use crate::python_tool::{pretty, python_error, text_arg, truthy};

const TIMEOUT: f64 = 8.0;
/// The scanned text is often attacker-controlled. Without this cap a page could
/// make the scanner send one request for each of thousands of made-up tokens.
pub(crate) const MAX_PROBES: usize = 50;

pub(crate) type SecretPattern = (&'static str, Regex);

/// In the order that Python checks them. A pattern with a group holds the bare
/// secret in it.
pub(crate) static SECRET_PATTERNS: LazyLock<Vec<SecretPattern>> = LazyLock::new(|| {
    compile(&[
        (
            "aws_access_key_id",
            r"(?:A3T[A-Z0-9]|AKIA|AGPA|AIDA|AROA|AIPA|ANPA|ANVA|ASIA)[A-Z0-9]{16}",
        ),
        (
            "aws_secret_access_key",
            r#"(?i)aws[^\n]{0,30}?['\"]([A-Za-z0-9/+=]{40})['\"]"#,
        ),
        ("github_token", r"gh[pousr]_[A-Za-z0-9]{36}"),
        (
            "github_fine_grained_token",
            r"github_pat_[A-Za-z0-9]{22}_[A-Za-z0-9]{59}",
        ),
        ("slack_token", r"xox[baprs]-[A-Za-z0-9-]{10,48}"),
        (
            "slack_webhook",
            r"https://hooks\.slack\.com/services/T[A-Za-z0-9_]+/B[A-Za-z0-9_]+/[A-Za-z0-9_]+",
        ),
        ("openai_api_key", r"sk-(?:proj-)?[A-Za-z0-9_-]{20,}"),
        (
            "stripe_api_key",
            r"(?:sk|rk)_(?:live|test)_[A-Za-z0-9]{24,}",
        ),
        ("google_api_key", r"AIza[0-9A-Za-z_-]{35}"),
        ("gitlab_pat", r"glpat-[A-Za-z0-9_-]{20}"),
        ("twilio_api_key", r"SK[0-9a-fA-F]{32}"),
        (
            "sendgrid_api_key",
            r"SG\.[A-Za-z0-9_-]{22}\.[A-Za-z0-9_-]{43}",
        ),
        (
            "private_key",
            r"-----BEGIN (?:RSA |EC |DSA |OPENSSH |PGP )?PRIVATE KEY-----",
        ),
        (
            "jwt",
            r"eyJ[A-Za-z0-9_-]{10,}\.eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}",
        ),
    ])
});

pub(crate) fn compile(patterns: &[(&'static str, &str)]) -> Vec<SecretPattern> {
    patterns
        .iter()
        .map(|(name, pattern)| (*name, regex(pattern)))
        .collect()
}

/// A secret with its pattern and line, in the order Python finds them.
#[derive(Debug, PartialEq)]
pub(crate) struct Match {
    pub pattern: &'static str,
    pub secret: String,
    pub line: usize,
}

/// Finds each distinct secret once per line and pattern.
pub(crate) fn find_secrets<'p>(
    text: &str,
    patterns: impl Iterator<Item = &'p SecretPattern> + Clone,
) -> Result<Vec<Match>, Fail> {
    let mut found = Vec::new();
    for (line, content) in (1..).zip(split_lines(text)) {
        for (pattern, compiled) in patterns.clone() {
            let mut seen = HashSet::new();
            for captures in compiled.captures_iter(content) {
                let captures = captures.map_err(regex_error)?;
                let secret = captures.get(1).or_else(|| captures.get(0));
                let secret = secret.map_or("", |secret| secret.as_str());
                if seen.insert(secret) {
                    found.push(Match {
                        pattern,
                        secret: secret.into(),
                        line,
                    });
                }
            }
        }
    }
    Ok(found)
}

pub(crate) fn basic_auth(user: &str, password: &str) -> String {
    format!("Basic {}", STANDARD.encode(format!("{user}:{password}")))
}

/// The request that asks the issuer about a secret, before the limits of the
/// calling tool. `None` when this module knows no probe for the pattern.
pub(crate) fn probe_request(pattern: &str, secret: &str) -> Option<HttpRequest> {
    let bearer = format!("Bearer {secret}");
    let get = |url: &str| HttpRequest::new("GET", url, TIMEOUT);
    Some(match pattern {
        "github_token" | "github_fine_grained_token" => get("https://api.github.com/user")
            .header("authorization", bearer)
            .header("accept", "application/vnd.github+json"),
        "openai_api_key" => get("https://api.openai.com/v1/models").header("authorization", bearer),
        "stripe_api_key" => {
            get("https://api.stripe.com/v1/account").header("authorization", basic_auth(secret, ""))
        }
        "slack_token" => HttpRequest::new("POST", "https://slack.com/api/auth.test", TIMEOUT)
            .header("authorization", bearer),
        "gitlab_pat" => get("https://gitlab.com/api/v4/user").header("private-token", secret),
        "sendgrid_api_key" => {
            get("https://api.sendgrid.com/v3/scopes").header("authorization", bearer)
        }
        _ => return None,
    })
}

/// Whether the issuer accepted the secret, or `None` when its answer says nothing.
pub(crate) fn is_live(pattern: &str, response: &HttpResponse) -> Option<bool> {
    if response.status != 200 || pattern != "slack_token" {
        return Some(response.status == 200);
    }
    let body = response.json().ok()?;
    Some(body.as_object()?.get("ok").is_some_and(truthy))
}

async fn liveness(
    host: &dyn ProbeHost,
    request: HttpRequest,
    pattern: &str,
) -> Result<&'static str, Fail> {
    let live = match send(host, request).await {
        Ok(response) => is_live(pattern, &response),
        // The Python tool does not handle this one.
        Err(error) if error.kind == "InvalidURL" => {
            return Err(python_error("InvalidURL", error.message));
        }
        Err(_) => None,
    };
    Ok(match live {
        Some(true) => "live",
        Some(false) => "dead",
        None => "unvalidated",
    })
}

async fn scan_secrets(call: &ProbeCall, text: &str) -> Result<String, Fail> {
    let rules = RoeRules::load(&*call.host, call.workspace.as_deref());
    let mut statuses: HashMap<(&str, String), &str> = HashMap::new();
    let mut probes = 0;
    let mut secrets = Vec::new();
    for found in find_secrets(text, SECRET_PATTERNS.iter())? {
        let key = (found.pattern, found.secret.clone());
        let status = match statuses.get(&key) {
            Some(status) => status,
            None => {
                let request =
                    probe_request(found.pattern, &found.secret).filter(|_| probes < MAX_PROBES);
                let status = match request {
                    Some(request) if rules.authorizes_probes() => {
                        probes += 1;
                        liveness(&*call.host, request, found.pattern).await?
                    }
                    _ => "unvalidated",
                };
                statuses.insert(key, status);
                status
            }
        };
        secrets.push(json!({
            "secret": found.secret,
            "line": found.line,
            "pattern": found.pattern,
            "status": status,
        }));
    }
    Ok(pretty(&json!({"count": secrets.len(), "secrets": secrets})))
}

fn call<'a>(
    _name: &'a str,
    call: &'a ProbeCall,
    args: &'a Map<String, Value>,
) -> Fut<'a, Result<String, Fail>> {
    Box::pin(scan_secrets(call, text_arg(args, "js_content", "")))
}

pub fn tools() -> Vec<ToolRef> {
    vec![probe_tool(
        "scan_secrets",
        "Scan JavaScript for leaked credentials and probe each for liveness.\n\nWHEN TO USE: After fetching client-side JS (inline ``<script>`` blocks,\nbundled ``app.js``, source-map originals). Surfaces hard-coded API\nkeys, tokens, and private keys, and — for credential types we can probe\n— tells you which ones are *still live* so you can prioritise.\n\nDetected types include AWS access keys, GitHub tokens, Slack tokens and\nwebhooks, OpenAI/Stripe/Google/GitLab/Twilio/SendGrid keys, generic PEM\nprivate keys, and JWTs.\n\nArgs:\n    js_content: Raw JavaScript source to scan.\n\nReturns:\n    JSON string of the form::\n\n        {\n          \"count\": <int>,\n          \"secrets\": [\n            {\"secret\": \"<value>\", \"line\": <int>,\n             \"pattern\": \"<type>\", \"status\": \"live|dead|unvalidated\"},\n            ...\n          ]\n        }\n\n    ``status`` is ``live`` / ``dead`` when a probe ran and resolved,\n    and ``unvalidated`` when no probe exists for that type or the probe\n    could not reach the API.",
        &[("js_content", None)],
        call,
    )]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::python_tool::parity;
    use crate::research::recon_replay as replay;

    const CASES: &str = include_str!("../../fixtures/parity-units/recon_secret_scanner.json");

    #[tokio::test]
    async fn scans_match_recorded_python_calls() {
        replay::assert_tools_match(CASES, &tools(), call).await;
    }

    #[tokio::test]
    async fn graph_call_without_a_scope_finds_secrets_but_sends_nothing() {
        let args = json!({"js_content": format!("k='glpat-{}'", "a".repeat(20))});
        let reply = parity::invoke_in_graph(tools(), "scan_secrets", args, None).await;
        assert!(reply.contains(r#""count": 1"#), "{reply}");
        assert!(reply.contains(r#""status": "unvalidated""#), "{reply}");
    }
}
