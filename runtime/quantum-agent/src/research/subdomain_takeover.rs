//! Subdomain takeover checks: CNAMEs that point at unclaimed cloud resources.
//!
//! The RoE is checked before the first DNS or HTTP request.

use futures::future::join_all;
use quantum_agent_harness::backends::Fut;
use quantum_agent_harness::prelude::{Fail, ToolRef};
use serde_json::{Map, Value, json};

use super::probe_host::{HttpRequest, ProbeCall, ProbeHost, probe_roots, probe_tool};
use super::python_text::{prefix, split_lines, to_text};
use super::roe_gate::{Decision, GateError, RoeRules, gated_get, refusal};
use crate::evidence::{python_repr, python_repr_str};
use crate::python_tool::{pretty, strip, text_arg};

const TIMEOUT: f64 = 10.0;
const MAX_BODY_CHARS: usize = 100_000;
const USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36";

/// Provider, CNAME patterns, and the text of its page for an unclaimed name.
const SERVICES: &[(&str, &[&str], &str)] = &[
    (
        "GitHub Pages",
        &["*.github.io"],
        "There isn't a GitHub Pages site here",
    ),
    (
        "Heroku",
        &["*.herokuapp.com", "*.herokussl.com"],
        "No such app",
    ),
    (
        "AWS S3",
        &["*.s3.amazonaws.com", "*.s3-website"],
        "NoSuchBucket",
    ),
    (
        "Shopify",
        &["*.myshopify.com"],
        "Sorry, this shop is currently unavailable",
    ),
    ("Fastly", &["*.fastly.net"], "Fastly error: unknown domain"),
    ("Pantheon", &["*.pantheonsite.io"], "404 error unknown site"),
    ("Tumblr", &["*.tumblr.com"], "There's nothing here"),
    (
        "WordPress.com",
        &["*.wordpress.com"],
        "Do you want to register",
    ),
    (
        "Azure",
        &[
            "*.azurewebsites.net",
            "*.cloudapp.azure.com",
            "*.trafficmanager.net",
            "*.blob.core.windows.net",
        ],
        "404 Web Site not found",
    ),
    ("Surge.sh", &["*.surge.sh"], "project not found"),
    ("Fly.io", &["*.fly.dev"], "not found"),
    (
        "Netlify",
        &["*.netlify.app", "*.netlify.com"],
        "Not Found - Request ID",
    ),
    (
        "Cargo Collective",
        &["*.cargocollective.com"],
        "404 Not Found",
    ),
    (
        "Ghost",
        &["*.ghost.io"],
        "The thing you were looking for is no longer here",
    ),
    (
        "Unbounce",
        &["*.unbouncepages.com"],
        "The requested URL was not found on this server",
    ),
    ("Zendesk", &["*.zendesk.com"], "Help Center Closed"),
    ("Bitbucket", &["*.bitbucket.io"], "Repository not found"),
    (
        "UserVoice",
        &["*.uservoice.com"],
        "This UserVoice subdomain is currently available",
    ),
    (
        "Feedpress",
        &["redirect.feedpress.me"],
        "The feed has not been found",
    ),
    (
        "Agile CRM",
        &["*.agilecrm.com"],
        "Sorry, this page is no longer available",
    ),
    ("Tilda", &["*.tilda.ws"], "Please renew your subscription"),
    (
        "Smartling",
        &["*.smartling.com"],
        "Domain is not configured",
    ),
    ("Readme.io", &["*.readme.io"], "Project doesnt exist"),
    (
        "HubSpot",
        &["*.hs-sites.com", "*.hubspot.net"],
        "Domain not found",
    ),
];

async fn resolve_cname(host: &dyn ProbeHost, subdomain: &str) -> Vec<String> {
    if let Some(output) = host.dig_cname(subdomain).await {
        return split_lines(strip(&output))
            .into_iter()
            .map(|line| strip(line).trim_end_matches('.').to_lowercase())
            .filter(|line| !line.is_empty())
            .collect();
    }
    let full_name = host.full_name(subdomain).await.to_lowercase();
    if full_name.is_empty() || full_name == subdomain {
        vec![]
    } else {
        vec![full_name]
    }
}

fn matches_cname(cname: &str, pattern: &str) -> bool {
    let name = pattern.strip_prefix("*.").unwrap_or(pattern);
    cname == name
        || cname
            .strip_suffix(name)
            .is_some_and(|rest| rest.ends_with('.'))
}

/// The provider and its page text for the first CNAME that has one.
fn find_service(cnames: &[String]) -> Option<(&'static str, &'static str)> {
    cnames.iter().find_map(|cname| {
        SERVICES
            .iter()
            .find(|(_, patterns, _)| patterns.iter().any(|pattern| matches_cname(cname, pattern)))
            .map(|(service, _, fingerprint)| (*service, *fingerprint))
    })
}

enum Probe {
    /// HTTP status, and whether the page has the provider's text.
    Answered(u16, bool),
    Unreachable,
    Refused(String, Decision),
}

async fn fingerprint(
    host: &dyn ProbeHost,
    subdomain: &str,
    text: &str,
    rules: &RoeRules,
) -> Result<Probe, Fail> {
    for scheme in ["https", "http"] {
        let mut request = HttpRequest::new("GET", format!("{scheme}://{subdomain}/"), TIMEOUT)
            .header("user-agent", USER_AGENT);
        request.trusted_roots = probe_roots(host)?;
        match gated_get(host, &request, rules).await {
            Ok(response) => {
                let body = response.text();
                let body = prefix(&body, MAX_BODY_CHARS).to_lowercase();
                let found = body.contains(&text.to_lowercase());
                return Ok(Probe::Answered(response.status, found));
            }
            Err(GateError::Refused(host, decision)) => return Ok(Probe::Refused(host, decision)),
            Err(GateError::Raised(error)) => return Err(error),
            Err(GateError::Http(_)) => {}
        }
    }
    Ok(Probe::Unreachable)
}

/// Confidence in a takeover and the sentence that explains it.
fn assess(
    service: &str,
    text: &str,
    status: Option<u16>,
    found: bool,
    nxdomain: bool,
) -> (&'static str, String) {
    if found {
        let text = python_repr_str(text);
        let details = format!(
            "CNAME points to {service} and the error fingerprint ({text}) was confirmed. Takeover highly likely."
        );
        return ("high", details);
    }
    match status {
        Some(status) if status < 400 && !nxdomain => (
            "low",
            format!(
                "CNAME points to {service} but the resource appears active (HTTP {status}). Low takeover likelihood."
            ),
        ),
        _ => {
            let evidence = if nxdomain {
                "NXDOMAIN detected"
            } else {
                "HTTP error received"
            };
            let details = format!(
                "CNAME points to {service}. {evidence} but fingerprint not confirmed. Manual verification recommended."
            );
            ("medium", details)
        }
    }
}

fn refused(subdomain: &str, host: &str, decision: &Decision) -> Value {
    let mut reply = Map::new();
    reply.insert("subdomain".into(), json!(subdomain));
    refusal(reply, host, decision).into()
}

async fn check(call: &ProbeCall, subdomain: &str) -> Result<Value, Fail> {
    let host = &*call.host;
    let subdomain = &*strip(subdomain).to_lowercase();
    if subdomain.is_empty() {
        return Ok(json!({"error": "empty subdomain", "subdomain": subdomain}));
    }
    let rules = RoeRules::load(host, call.workspace.as_deref());
    let decision = rules.evaluate(subdomain);
    if !decision.allow {
        return Ok(refused(subdomain, subdomain, &decision));
    }
    let cnames = resolve_cname(host, subdomain).await;
    let nxdomain = !host.resolves(subdomain).await;
    let mut reply = json!({
        "subdomain": subdomain,
        "scope": "allowed",
        "cnames": cnames,
        "dangling_cname": !cnames.is_empty() && nxdomain,
        "nxdomain": nxdomain,
        "service_match": null,
        "fingerprint_match": false,
        "takeover_possible": false,
        "confidence": "none",
        "details": null,
    });
    let Some((service, text)) = find_service(&cnames) else {
        reply["details"] = json!(if cnames.is_empty() {
            "No CNAME records found; not a takeover candidate.".to_owned()
        } else {
            let cnames = python_repr(&json!(cnames));
            format!("CNAME(s) {cnames} do not match any known vulnerable service.")
        });
        return Ok(reply);
    };
    let (status, found) = match fingerprint(host, subdomain, text, &rules).await? {
        Probe::Answered(status, found) => (Some(status), found),
        Probe::Unreachable => (None, false),
        // A refused redirect does not show that the resource is unclaimed.
        Probe::Refused(host, decision) => return Ok(refused(subdomain, &host, &decision)),
    };
    let (confidence, details) = assess(service, text, status, found, nxdomain);
    reply["service_match"] = json!(service);
    reply["fingerprint_match"] = json!(found);
    reply["http_status"] = json!(status);
    reply["confidence"] = json!(confidence);
    reply["takeover_possible"] = json!(confidence != "low");
    reply["details"] = json!(details);
    Ok(reply)
}

/// The names in a JSON array or in lines of text; `None` for a broken array.
fn parse_names(raw: &str) -> Option<Vec<String>> {
    let names: Vec<String> = if raw.starts_with('[') {
        let parsed: Vec<Value> = serde_json::from_str(raw).ok()?;
        parsed.iter().map(to_text).collect()
    } else {
        split_lines(raw).into_iter().map(str::to_owned).collect()
    };
    let names = names.iter().map(|name| strip(name).to_owned());
    Some(names.filter(|name| !name.is_empty()).collect())
}

async fn check_all(call: &ProbeCall, raw: &str) -> Result<Value, Fail> {
    let raw = strip(raw);
    let Some(names) = parse_names(raw) else {
        return Ok(json!({"error": "invalid JSON array", "input": prefix(raw, 200)}));
    };
    if names.is_empty() {
        return Ok(json!({"error": "no subdomains provided", "total": 0}));
    }
    let checks = join_all(names.iter().map(|name| check(call, name))).await;
    let mut results = Vec::new();
    for (name, result) in names.iter().zip(checks) {
        results.push(match result {
            Ok(reply) => reply,
            Err(Fail::Py(kind, message)) => {
                json!({"subdomain": name, "error": format!("{kind}: {message}")})
            }
            Err(other) => return Err(other),
        });
    }
    let vulnerable = results
        .iter()
        .filter(|reply| matches!(reply["confidence"].as_str(), Some("high" | "medium")))
        .count();
    Ok(json!({"total": results.len(), "vulnerable": vulnerable, "results": results}))
}

fn call<'a>(
    name: &'a str,
    call: &'a ProbeCall,
    args: &'a Map<String, Value>,
) -> Fut<'a, Result<String, Fail>> {
    Box::pin(async move {
        let reply = match name {
            "check_subdomain_takeover" => check(call, text_arg(args, "subdomain", "")).await?,
            _ => check_all(call, text_arg(args, "subdomains_json", "")).await?,
        };
        Ok(pretty(&reply))
    })
}

pub fn tools() -> Vec<ToolRef> {
    vec![
        probe_tool(
            "check_subdomain_takeover",
            "Check a single subdomain for potential subdomain takeover.\n\nWHEN TO USE: During recon, after subdomain enumeration.  Run this on\ndiscovered subdomains to identify dangling CNAMEs pointing at unclaimed\ncloud / SaaS resources.  A successful match (confidence ``high``)\nindicates the subdomain can likely be claimed by registering the target\nservice resource.\n\nPerforms DNS CNAME resolution, matches against known vulnerable services,\nthen makes a single HTTP probe to confirm the provider error fingerprint.\nEgress is refused before any DNS or HTTP request when the engagement\nRoE is missing, empty, or does not allow the target subdomain.\n\nArgs:\n    subdomain: Fully qualified subdomain to check (e.g. ``staging.example.com``).\n\nReturns:\n    JSON string with ``cnames``, ``service_match``, ``fingerprint_match``,\n    ``takeover_possible``, ``confidence``, and ``details``.",
            &[("subdomain", None)],
            call,
        ),
        probe_tool(
            "bulk_subdomain_takeover",
            "Check multiple subdomains for potential subdomain takeover.\n\nWHEN TO USE: After subdomain enumeration (e.g. from subfinder output),\nbatch-check a list of subdomains for dangling CNAME takeover opportunities.\n\nAccepts either a JSON array of strings or a newline-separated list.\nRuns :func:`check_subdomain_takeover` for each entry and returns an\naggregated summary.\n\nArgs:\n    subdomains_json: JSON array ``[\"sub1.example.com\", ...]`` **or**\n        newline-separated subdomain list.\n\nReturns:\n    JSON string with ``total``, ``vulnerable`` (count with confidence\n    ≥ medium), and a ``results`` list of individual check results.",
            &[("subdomains_json", None)],
            call,
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::python_tool::parity;
    use crate::research::recon_replay as replay;

    const CASES: &str = include_str!("../../fixtures/parity-units/recon_subdomain_takeover.json");

    #[tokio::test]
    async fn checks_match_recorded_python_calls() {
        replay::assert_tools_match(CASES, &tools(), call).await;
    }

    #[tokio::test]
    async fn graph_call_without_a_scope_is_refused() {
        let args = json!({"subdomains_json": "a.test\nb.test"});
        let reply = parity::invoke_in_graph(tools(), "bulk_subdomain_takeover", args, None).await;
        assert_eq!(reply.matches("ROE_CONFIG_MISSING").count(), 2, "{reply}");
    }
}
