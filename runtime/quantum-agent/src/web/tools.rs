//! The web exploitation tools: JWT, GraphQL, OAuth and cookie analysers, and an
//! HTTP client that remembers its requests.

use std::path::Path;
use std::sync::LazyLock;

use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use serde_json::{Map, Value, json};

use super::http::{Call, SharedSession};
use super::{cookie, graphql, jwt, oauth};
use crate::python_json::{self, pretty};
use crate::python_tool::{argument_schema, python_error, python_tool, text_arg};
use crate::python_value::{Dict, Py, dict, error_line, error_text, split_lines};

/// Characters of a response body that a reply shows.
const MAX_BODY: usize = 4000;

fn flag(args: &Map<String, Value>, name: &str) -> bool {
    args.get(name).and_then(Value::as_bool).unwrap_or(false)
}

fn error(message: impl Into<String>) -> String {
    pretty(&dict([("error", Py::Str(message.into()))]))
}

fn jwt_parse(token: &str) -> Result<String, Fail> {
    let token = jwt::parse_token(token)?;
    Ok(pretty(&dict([
        ("header", Py::Dict(token.header)),
        ("claims", Py::Dict(token.claims)),
        ("findings", token.findings.into()),
        ("expired", token.expired.into()),
    ])))
}

/// `json.loads(text) if text else default`.
fn optional_json(text: &str, default: Py) -> Result<Py, Fail> {
    if text.is_empty() {
        Ok(default)
    } else {
        python_json::loads(text)
    }
}

fn jwt_forge(args: &Map<String, Value>) -> Result<String, Fail> {
    let forge = || {
        let claims = optional_json(text_arg(args, "claims_json", ""), Py::Dict(Dict::new()))?;
        let header = optional_json(text_arg(args, "header_json", ""), Py::None)?;
        let alg = text_arg(args, "alg", "none");
        jwt::forge_token(&claims, alg, text_arg(args, "secret", ""), &header)
    };
    match forge() {
        Ok(token) => Ok(pretty(&dict([("token", token.into())]))),
        Err(failure) if python_json::is_value_error(&failure) => Ok(error(error_text(&failure))),
        Err(failure) => Err(failure),
    }
}

fn jwt_crack(token: &str, wordlist: &str) -> Result<String, Fail> {
    let token = jwt::parse_token(token)?;
    let candidates = if wordlist.is_empty() {
        jwt::DEFAULT_WEAK_SECRETS.to_vec()
    } else {
        split_lines(wordlist)
    };
    let secret = jwt::crack_hs_secret(&token, &candidates)?;
    Ok(pretty(&dict([
        ("cracked", secret.is_some().into()),
        ("secret", secret.into()),
        ("tried", candidates.len().into()),
    ])))
}

fn graphql_plan(introspection: &str) -> Result<String, Fail> {
    let data = match python_json::loads(introspection) {
        Ok(data) => data,
        Err(failure) if python_json::is_decode_error(&failure) => {
            let reason = error_text(&failure);
            return Ok(error(format!("introspection must be JSON: {reason}")));
        }
        Err(failure) => return Err(failure),
    };
    let schema = graphql::Schema::from_introspection(&data)?;
    let candidates: Vec<Py> = schema
        .idor_candidates()?
        .into_iter()
        .map(|candidate| {
            dict([
                ("kind", candidate.kind.into()),
                ("field", candidate.field),
                ("args", Py::List(candidate.args)),
                ("sample_query", candidate.sample_query.into()),
            ])
        })
        .collect();
    let query_count = schema.query_fields()?.len();
    let mutation_count = schema.mutation_fields()?.len();
    Ok(pretty(&dict([
        ("query_type", schema.query_type),
        ("mutation_type", schema.mutation_type),
        ("idor_candidates", Py::List(candidates)),
        ("query_count", query_count.into()),
        ("mutation_count", mutation_count.into()),
    ])))
}

fn oauth_audit(args: &Map<String, Value>) -> Result<String, Fail> {
    let findings = oauth::analyze_oauth_callback(
        text_arg(args, "callback_url", ""),
        Some(text_arg(args, "initial_request_url", "")),
        flag(args, "public_client"),
    )?;
    let findings = findings.iter().map(oauth::Finding::to_dict).collect();
    Ok(pretty(&Py::List(findings)))
}

fn cookie_audit(args: &Map<String, Value>) -> Result<String, Fail> {
    let flags = cookie::Flags {
        secure: flag(args, "secure"),
        http_only: flag(args, "http_only"),
        same_site: text_arg(args, "same_site", ""),
    };
    let name = text_arg(args, "name", "");
    let analysis = cookie::analyze_cookie(name, text_arg(args, "value", ""), &flags)?;
    Ok(pretty(&analysis.to_dict()?))
}

fn call(name: &str, _workspace: Option<&Path>, args: &Map<String, Value>) -> Result<String, Fail> {
    match name {
        "jwt_parse" => jwt_parse(text_arg(args, "token", "")),
        "jwt_forge" => jwt_forge(args),
        "jwt_crack" => jwt_crack(text_arg(args, "token", ""), text_arg(args, "wordlist", "")),
        "graphql_plan" => graphql_plan(text_arg(args, "introspection_json", "")),
        "oauth_audit" => oauth_audit(args),
        "cookie_audit" => cookie_audit(args),
        _ => Err(python_error("ValueError", format!("unknown tool: {name}"))),
    }
}

/// Python `json.loads(text) if text else {}`, where only a syntax error is caught.
fn request_headers(text: &str) -> Result<Option<Py>, Fail> {
    match optional_json(text, Py::Dict(Dict::new())) {
        Ok(headers) => Ok(Some(headers)),
        Err(failure) if python_json::is_decode_error(&failure) => Ok(None),
        Err(failure) => Err(failure),
    }
}

/// `response.text()`: the first 4000 characters.
fn shown_body(body: &[u8]) -> String {
    let text = String::from_utf8_lossy(body);
    let extra = text.chars().count().saturating_sub(MAX_BODY);
    if extra == 0 {
        return text.into_owned();
    }
    let shown: String = text.chars().take(MAX_BODY).collect();
    format!("{shown}\n[...{extra} truncated]")
}

async fn http_request(session: &SharedSession, args: &Map<String, Value>) -> Result<String, Fail> {
    let Some(headers) = request_headers(text_arg(args, "headers_json", "{}"))? else {
        return Ok(error("Invalid headers JSON"));
    };
    let method = text_arg(args, "method", "").to_uppercase();
    let call = Call {
        method: &method,
        url: text_arg(args, "url", ""),
        headers: &headers,
        body: text_arg(args, "body", ""),
        tag: text_arg(args, "tag", ""),
    };
    let sent = match session.get() {
        Ok(session) => session.request(call).await,
        Err(failure) => Err(failure),
    };
    let reply = match sent {
        Ok(reply) => reply,
        Err(failure) => return Ok(error(error_line(&failure))),
    };
    Ok(pretty(&dict([
        ("status", reply.entry.status.into()),
        ("headers", reply.headers),
        ("body", shown_body(&reply.body).into()),
        ("elapsed_ms", reply.entry.elapsed_ms.into()),
        ("request_id", reply.entry.id.into()),
    ])))
}

/// Python `items[-count:]`, so 0 keeps everything and -n drops the first n.
fn last<T>(mut items: Vec<T>, count: i64) -> Vec<T> {
    let distance = usize::try_from(count.unsigned_abs()).unwrap_or(usize::MAX);
    let start = if count > 0 {
        items.len().saturating_sub(distance)
    } else {
        distance.min(items.len())
    };
    items.split_off(start)
}

fn http_history(session: &SharedSession, args: &Map<String, Value>) -> Result<String, Fail> {
    let session = session.get()?;
    let query = text_arg(args, "query", "");
    let last_n = args.get("last_n").and_then(Value::as_i64).unwrap_or(10);
    let mut entries = session.search(query);
    if query.is_empty() {
        entries = last(entries, last_n);
    }
    let entries: Vec<Py> = last(entries, last_n)
        .into_iter()
        .map(|entry| {
            dict([
                ("id", entry.id.into()),
                ("method", entry.method.into()),
                ("url", entry.url.into()),
                ("tag", entry.tag.into()),
                ("status", entry.status.into()),
                ("elapsed_ms", entry.elapsed_ms.into()),
            ])
        })
        .collect();
    Ok(pretty(&Py::List(entries)))
}

/// The analysers that read only their arguments.
fn offline_tools() -> Vec<ToolRef> {
    vec![
        python_tool(
            "jwt_parse",
            "Parse a JWT and surface known header / claim findings.\n\nReturns a JSON object with the decoded header, claims, and any\nsecurity findings (alg=none, no-exp, jku/kid injection, etc.).",
            &[("token", None)],
            call,
        ),
        python_tool(
            "jwt_forge",
            "Forge a JWT with arbitrary claims/algorithm.\n\nArgs:\n    claims_json: JSON object for the body. Example:\n        ``'{\"sub\":\"admin\",\"exp\":9999999999}'``\n    alg: none | HS256 | HS384 | HS512\n    secret: Required for HS* algs\n    header_json: Optional JSON for extra header fields (kid, jku, x5u)\n\nReturns:\n    JSON with the forged token string.",
            &[
                ("claims_json", None),
                ("alg", Some(json!("none"))),
                ("secret", Some(json!(""))),
                ("header_json", Some(json!(""))),
            ],
            call,
        ),
        python_tool(
            "jwt_crack",
            "Dictionary-attack an HS* JWT with a candidate wordlist.\n\n``wordlist`` is a newline-separated list. If empty, the default\nweak-secret list is used (seeds from ``DEFAULT_WEAK_SECRETS``).",
            &[("token", None), ("wordlist", Some(json!("")))],
            call,
        ),
        python_tool(
            "graphql_plan",
            "Parse a GraphQL introspection blob, list IDOR candidates, and\nauto-generate a baseline query for each.\n\n``introspection_json`` should be the full JSON body returned by the\nserver for the introspection query.",
            &[("introspection_json", None)],
            call,
        ),
        python_tool(
            "oauth_audit",
            "Audit an OAuth / OIDC callback URL for canonical RFC issues.\n\nFlags missing/predictable state, missing nonce, implicit flow,\nPKCE absence, open redirect_uri, scope over-request, etc.",
            &[
                ("callback_url", None),
                ("initial_request_url", Some(json!(""))),
                ("public_client", Some(json!(false))),
            ],
            call,
        ),
        python_tool(
            "cookie_audit",
            "Classify a cookie and flag framework + entropy + transport issues.",
            &[
                ("name", None),
                ("value", None),
                ("secure", Some(json!(false))),
                ("http_only", Some(json!(false))),
                ("same_site", Some(json!(""))),
            ],
            call,
        ),
    ]
}

fn http_tools(session: &SharedSession) -> Vec<ToolRef> {
    let (sender, history) = (session.clone(), session.clone());
    vec![
        tool_fn(
            "http_request",
            "Send an HTTP request and return the response.\n\nArgs:\n    method: HTTP method (GET, POST, PUT, DELETE, PATCH, HEAD, OPTIONS)\n    url: Target URL\n    headers_json: JSON string of headers dict\n    body: Request body (for POST/PUT/PATCH)\n    tag: Optional tag for organizing requests in history\n\nReturns:\n    JSON with status, headers, body (truncated), elapsed_ms, request_id",
            argument_schema(&[
                ("method", None),
                ("url", None),
                ("headers_json", Some(json!("{}"))),
                ("body", Some(json!(""))),
                ("tag", Some(json!(""))),
            ]),
            move |args, _runtime| {
                let session = sender.clone();
                async move { http_request(&session, &args).await.map(Value::String) }
            },
        )
        .into_ref(),
        tool_fn(
            "http_history",
            "Search or list recent HTTP request/response history.\n\nArgs:\n    query: Search term (matches URL, method, status, tag). Empty = list recent.\n    last_n: Number of recent entries to return (default 10)\n\nReturns:\n    JSON list of {id, method, url, status, tag, elapsed_ms}",
            argument_schema(&[("query", Some(json!(""))), ("last_n", Some(json!(10)))]),
            move |args, _runtime| {
                let session = history.clone();
                async move { http_history(&session, &args).map(Value::String) }
            },
        )
        .into_ref(),
    ]
}

/// The cookies and history that every agent of this process shares.
static SESSION: LazyLock<SharedSession> = LazyLock::new(SharedSession::default);

pub fn tools() -> Vec<ToolRef> {
    let mut tools = offline_tools();
    tools.extend(http_tools(&SESSION));
    tools
}

#[cfg(test)]
mod tests;
