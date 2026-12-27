//! JWT, OAuth callback and cookie analysis on the engagement graph.

use quantum_agent_harness::prelude::{Fail, ToolRef};
use serde_json::{Value, json};
use sha1::{Digest, Sha1};

use super::kg_graph::{GraphTool, Step, Store, graph_tool, neo4j_store};
use super::kg_solidity::severity_name;
use crate::python_call::Args;
use crate::python_json::json_value;
use crate::python_object::{Dict, Py};
use crate::python_url::SplitUrl;
use crate::reporting::kg::KnowledgeGraph;
use crate::web::cookie_engine::{Analysis, Flags, analyze_cookie};
use crate::web::jwt_token::{Token, parse_token};
use crate::web::oauth::{OAuthFinding, analyze_oauth_callback};

const JWT: &str = "Parse a JWT and lift suspicious indicators into graph vulnerabilities.";
const OAUTH: &str = "Analyze OAuth/OIDC callback flow and ingest findings.";
const COOKIE: &str = "Analyze a cookie/session token and persist suspicious findings.";

fn short_hash(text: &str) -> String {
    let digest = Sha1::digest(text.as_bytes());
    let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    hex[..12].to_owned()
}

/// Python `text or None`.
fn or_none(text: &str) -> Option<&str> {
    Some(text).filter(|text| !text.is_empty())
}

fn put_entrypoint(
    graph: &mut KnowledgeGraph,
    source: &str,
    analysis: &str,
    url: &SplitUrl,
) -> Result<String, Fail> {
    let props = json!({
        "source": analysis,
        "scheme": or_none(&url.scheme),
        "host": url.hostname_or_none(),
        "port": url.port()?,
    });
    Ok(graph.put(
        "Entrypoint",
        source,
        &format!("entrypoint::{source}"),
        props,
    ))
}

/// `source` as an entrypoint, when it is a URL with a scheme and a host.
fn url_entrypoint(
    graph: &mut KnowledgeGraph,
    source: &str,
    analysis: &str,
) -> Result<Option<String>, Fail> {
    if source.is_empty() {
        return Ok(None);
    }
    let url = SplitUrl::parse(source)?;
    if url.scheme.is_empty() || url.netloc.is_empty() {
        return Ok(None);
    }
    put_entrypoint(graph, source, analysis, &url).map(Some)
}

fn link_from(graph: &mut KnowledgeGraph, from: Option<&str>, to: &str, kind: &str, weight: f64) {
    if let Some(from) = from {
        graph.link(from, to, kind, weight);
    }
}

// ── JWT ─────────────────────────────────────────────────────────────────────

fn jwt_severity(finding: &str) -> &'static str {
    let text = finding.to_lowercase();
    let has = |part: &str| text.contains(part);
    if has("alg=none") {
        "critical"
    } else if has("key confusion") || has("path traversal") {
        "high"
    } else if has("no exp") || has("expired") {
        "medium"
    } else {
        "low"
    }
}

fn dict_json(dict: &Dict) -> Value {
    json_value(Py::Dict(dict.clone()))
}

fn save_jwt(
    graph: &mut KnowledgeGraph,
    token: &Token,
    hash: &str,
    source: &str,
) -> Result<Value, Fail> {
    let mut entry = url_entrypoint(graph, source, "jwt-analysis")?;
    if entry.is_none() && !source.is_empty() {
        let props = json!({"source": "jwt-analysis"});
        entry = Some(graph.put("Finding", source, &format!("context::{source}"), props));
    }
    let header = dict_json(&token.header);
    let mut nodes = Vec::new();
    for (index, finding) in (1..).zip(&token.findings) {
        let severity = jwt_severity(finding);
        let id = graph.put(
            "Vulnerability",
            &format!("[jwt] {finding}"),
            &format!("jwt::{hash}::{index}"),
            json!({
                "scanner": "jwt-analysis",
                "severity": severity,
                "finding": finding,
                "source": or_none(source),
                "alg": header.get("alg"),
                "kid": header.get("kid"),
                "jku": header.get("jku"),
            }),
        );
        link_from(graph, entry.as_deref(), &id, "HAS_VULN", 0.4);
        nodes.push(json!({"id": id, "severity": severity, "finding": finding}));
    }
    Ok(json!({
        "token_hash": hash,
        "header": header,
        "claims": dict_json(&token.claims),
        "findings": token.findings,
        "ingested_vulnerabilities": nodes.len(),
        "nodes": nodes,
        "stats": graph.ordered_stats(),
    }))
}

fn jwt_step(args: Args) -> Result<Step, Fail> {
    let token = args.required("token")?;
    let source = args.text("source", "")?.to_owned();
    let (parsed, hash) = (parse_token(token)?, short_hash(token));
    Step::change(move |graph| save_jwt(graph, &parsed, &hash, &source))
}

// ── OAuth ───────────────────────────────────────────────────────────────────

fn put_oauth(
    graph: &mut KnowledgeGraph,
    entry: &str,
    label: &str,
    finding: &OAuthFinding,
) -> Value {
    let severity = severity_name(&finding.severity);
    let id = graph.put(
        "Vulnerability",
        &format!("[oauth:{}] {}", finding.id, finding.title),
        &format!("oauth::{}::{label}", finding.id),
        json!({
            "scanner": "oauth-analysis",
            "rule_id": finding.id,
            "severity": severity,
            "description": finding.detail,
            "recommendation": finding.recommendation,
        }),
    );
    graph.link(entry, &id, "HAS_VULN", 0.4);
    json!({"id": id, "rule_id": finding.id, "severity": severity, "title": finding.title})
}

fn save_oauth(
    graph: &mut KnowledgeGraph,
    callback: &str,
    label: &str,
    findings: &[OAuthFinding],
) -> Result<Value, Fail> {
    let entry = put_entrypoint(graph, label, "oauth-analysis", &SplitUrl::parse(label)?)?;
    let nodes: Vec<_> = findings
        .iter()
        .map(|finding| put_oauth(graph, &entry, label, finding))
        .collect();
    let findings: Vec<_> = findings
        .iter()
        .map(|finding| {
            json!({
                "id": finding.id,
                "severity": finding.severity,
                "title": finding.title,
                "detail": finding.detail,
                "recommendation": finding.recommendation,
            })
        })
        .collect();
    Ok(json!({
        "callback_url": callback,
        "findings": findings,
        "ingested_vulnerabilities": nodes.len(),
        "nodes": nodes,
        "stats": graph.ordered_stats(),
    }))
}

fn oauth_step(args: Args) -> Result<Step, Fail> {
    let callback = args.required("callback_url")?.to_owned();
    let initial = args.text("initial_request_url", "")?;
    let public_client = args.boolean("public_client", false)?;
    let label = or_none(args.text("source", "")?)
        .unwrap_or(&callback)
        .to_owned();
    let findings = analyze_oauth_callback(&callback, or_none(initial), public_client);
    Step::change(move |graph| save_oauth(graph, &callback, &label, &findings))
}

// ── Cookies ─────────────────────────────────────────────────────────────────

fn cookie_severity(finding: &str) -> &'static str {
    let text = finding.to_lowercase();
    let has = |part: &str| text.contains(part);
    if has("predictable session") {
        "high"
    } else if has("httponly not set") || has("samesite") || has("secure flag not set") {
        "medium"
    } else {
        "low"
    }
}

fn save_cookie(
    graph: &mut KnowledgeGraph,
    analysis: &Analysis,
    source: &str,
) -> Result<Value, Fail> {
    let entry = url_entrypoint(graph, source, "cookie-analysis")?;
    let name = &analysis.name;
    let hash = short_hash(&format!("{name}:{}", analysis.value));
    let mut nodes = Vec::new();
    for (index, finding) in (1..).zip(&analysis.findings) {
        let severity = cookie_severity(finding);
        let id = graph.put(
            "Vulnerability",
            &format!("[cookie:{name}] {finding}"),
            &format!("cookie::{hash}::{index}"),
            json!({
                "scanner": "cookie-analysis",
                "severity": severity,
                "cookie_name": name,
                "framework": analysis.framework,
                "cookie_format": analysis.format,
                "source": or_none(source),
            }),
        );
        link_from(graph, entry.as_deref(), &id, "HAS_VULN", 0.5);
        nodes.push(json!({"id": id, "severity": severity, "finding": finding}));
    }
    if let (Py::Dict(decoded), "jwt") = (&analysis.decoded, analysis.format) {
        let secret = graph.put(
            "Secret",
            &format!("cookie::{name}"),
            &format!("cookie-secret::{hash}"),
            json!({"source": "cookie-analysis", "format": "jwt", "decoded": dict_json(decoded)}),
        );
        link_from(graph, entry.as_deref(), &secret, "LEAKS", 0.5);
    }
    Ok(json!({
        "analysis": json_value(analysis.to_dict()?),
        "ingested_vulnerabilities": nodes.len(),
        "nodes": nodes,
        "stats": graph.ordered_stats(),
    }))
}

fn cookie_step(args: Args) -> Result<Step, Fail> {
    let (name, value) = (args.required("name")?, args.required("value")?);
    let flags = Flags {
        secure: args.boolean("secure", false)?,
        http_only: args.boolean("http_only", false)?,
        same_site: args.text("same_site", "")?,
    };
    let source = args.text("source", "")?.to_owned();
    let analysis = analyze_cookie(name, value, &flags)?;
    Step::change(move |graph| save_cookie(graph, &analysis, &source))
}

fn tools_with_store(store: &Store) -> Vec<ToolRef> {
    let empty = |name: &'static str| (name, Some(json!("")));
    let off = |name: &'static str| (name, Some(json!(false)));
    let tool = |name, description, parameters: &[(&str, Option<Value>)], prepare| {
        graph_tool(
            store,
            GraphTool {
                name,
                description,
                parameters,
                degrades: true,
                prepare,
            },
        )
    };
    vec![
        tool(
            "kg_analyze_jwt",
            JWT,
            &[("token", None), empty("source")],
            jwt_step,
        ),
        tool(
            "kg_analyze_oauth_callback",
            OAUTH,
            &[
                ("callback_url", None),
                empty("initial_request_url"),
                off("public_client"),
                empty("source"),
            ],
            oauth_step,
        ),
        tool(
            "kg_analyze_cookie_value",
            COOKIE,
            &[
                ("name", None),
                ("value", None),
                off("secure"),
                off("http_only"),
                empty("same_site"),
                empty("source"),
            ],
            cookie_step,
        ),
    ]
}

/// Token, OAuth and cookie findings on the engagement graph. No role registers them.
pub fn tools() -> Vec<ToolRef> {
    tools_with_store(&neo4j_store())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::research::kg_graph::tests::{assert_replays, assert_runs_in_graph};

    #[tokio::test]
    async fn web_analysis_matches_recorded_python_calls() {
        assert_replays("kg_web", tools_with_store).await;
        assert_runs_in_graph("kg_web", tools_with_store).await;
    }
}
