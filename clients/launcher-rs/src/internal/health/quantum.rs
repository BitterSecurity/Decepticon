//! Read-only diagnostics for `decepticon doctor`.

use std::sync::LazyLock;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use regex::Regex;
use serde::Serialize;

use super::{
    DEFAULT_LANGGRAPH_PORT, DEFAULT_NEO4J_HTTP_PORT, local_client, probe_langgraph, published_port,
    quantum_api_token, with_token,
};
use crate::internal::config::{self, Env};
use crate::internal::platform::go::{Context, Error, Result, quote};
use crate::internal::platform::gojson::{self, go_struct};
use crate::internal::platform::http::Request;

pub const DEFAULT_SKILLOGY_PORT: &str = "9100";

const MAX_PROTOCOL_BYTES: usize = 64 << 10;
const QUANTUM_RUNTIME: &str = "quantum-rust";
const QUANTUM_SCHEMA: i64 = 1;

static NEO4J_DATABASE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new("^[A-Za-z0-9._-]+$").expect("the pattern is a constant"));

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct ProbeResult {
    pub ok: bool,
    pub detail: String,
}

impl ProbeResult {
    fn healthy(detail: impl Into<String>) -> Self {
        Self {
            ok: true,
            detail: detail.into(),
        }
    }

    fn failed(detail: impl ToString) -> Self {
        Self {
            ok: false,
            detail: detail.to_string(),
        }
    }
}

/// Whether the Quantum process and the knowledge graph each answer.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct RuntimeReport {
    pub ok: bool,
    pub quantum: ProbeResult,
    pub kg: ProbeResult,
}

pub fn diagnose_quantum_and_kg(ctx: &Context, env: &Env) -> RuntimeReport {
    let quantum = probe_quantum(ctx, env);
    let kg = probe_kg(ctx, env);
    RuntimeReport {
        ok: quantum.ok && kg.ok,
        quantum,
        kg,
    }
}

fn probe_quantum(ctx: &Context, env: &Env) -> ProbeResult {
    match probe_langgraph(ctx, env).and_then(|()| probe_quantum_protocol(ctx, env)) {
        Ok(()) => ProbeResult::healthy(
            "Quantum runtime quantum-rust schemaVersion 1 and decepticon assistant ready",
        ),
        Err(err) => ProbeResult::failed(err),
    }
}

go_struct! {
    struct Protocol {
        schema_version: i64 = "SchemaVersion", "schemaVersion";
        runtime: String = "Runtime", "runtime";
    }
}

/// Requires the identity of the live operator protocol.
pub fn probe_quantum_protocol(ctx: &Context, env: &Env) -> Result<()> {
    let port = published_port(env, "LANGGRAPH_PORT", DEFAULT_LANGGRAPH_PORT)?;
    let endpoint = format!("http://127.0.0.1:{port}/_decepticon/local/protocol");
    let (body, status) = host_get_with_token(ctx, &endpoint, &quantum_api_token(env))
        .map_err(|err| err.wrap(format!("Quantum protocol request failed ({endpoint})")))?;
    if status != 200 {
        return Err(Error::new(format!(
            "Quantum protocol returned HTTP {status} ({endpoint})"
        )));
    }
    let protocol: Protocol = gojson::unmarshal(&body)
        .map_err(|err| err.wrap(format!("Quantum protocol JSON is invalid ({endpoint})")))?;
    let (schema, runtime) = (protocol.schema_version, &protocol.runtime);
    if schema != QUANTUM_SCHEMA || runtime != QUANTUM_RUNTIME {
        return Err(Error::new(format!(
            "Quantum protocol identity mismatch at {endpoint}: schemaVersion={schema} runtime={}",
            quote(runtime)
        )));
    }
    Ok(())
}

/// Checks that Neo4j answers and, with a password, that a read-only query works.
pub fn probe_kg(ctx: &Context, env: &Env) -> ProbeResult {
    let port = match published_port(env, "NEO4J_HTTP_PORT", DEFAULT_NEO4J_HTTP_PORT) {
        Ok(port) => port,
        Err(err) => return ProbeResult::failed(err),
    };
    let base = format!("http://127.0.0.1:{port}");
    match host_get(ctx, &format!("{base}/")) {
        Ok((_, 200..=299)) => {}
        Ok((_, status)) => {
            return ProbeResult::failed(format!("Neo4j HTTP returned {status} ({base})"));
        }
        Err(err) => {
            return ProbeResult::failed(format!("Neo4j HTTP request failed ({base}): {err}"));
        }
    }
    let password = neo4j_password(env);
    if password.is_empty() {
        return ProbeResult::healthy(format!(
            "Neo4j HTTP reachable at {base}; authenticated query skipped because no Neo4j password is configured"
        ));
    }
    match probe_neo4j_query(ctx, env, &base, &password) {
        Ok(()) => ProbeResult::healthy(format!(
            "Neo4j HTTP reachable at {base} and authenticated RETURN 1 succeeded"
        )),
        Err(err) => ProbeResult::failed(err),
    }
}

go_struct! {
    struct QueryError {
        _message: String = "Message", "message";
    }
}

go_struct! {
    struct QueryAnswer {
        errors: Vec<QueryError> = "Errors", "errors";
    }
}

fn probe_neo4j_query(ctx: &Context, env: &Env, base: &str, password: &str) -> Result<()> {
    let database = config::get(env, "DECEPTICON_NEO4J_DATABASE", "neo4j");
    // It becomes part of the path, so nothing may change the route.
    if !NEO4J_DATABASE.is_match(&database) {
        let database = quote(&database);
        return Err(Error::new(format!(
            "invalid Neo4j database name {database}"
        )));
    }
    let user = config::get(env, "DECEPTICON_NEO4J_USER", "neo4j");
    let endpoint = format!("{base}/db/{database}/tx/commit");
    let login = STANDARD.encode(format!("{user}:{password}"));
    let request = Request::post(
        &*endpoint,
        r#"{"statements":[{"statement":"RETURN 1 AS ok"}]}"#,
    )
    .header("Content-Type", "application/json")
    .header("Accept", "application/json")
    .header("Authorization", &format!("Basic {login}"));
    let query = |outcome: &str| format!("Neo4j authenticated query {outcome} ({endpoint})");
    let response = local_client()
        .send(ctx, &request, MAX_PROTOCOL_BYTES + 1)
        .map_err(|failure| Error::from(failure).wrap(query("failed")))?;
    let body = response
        .read_all()
        .map_err(|err| err.wrap(query("read failed")))?;
    if response.status != 200 {
        let outcome = format!("returned HTTP {}", response.status);
        return Err(Error::new(query(&outcome)));
    }
    let answer: QueryAnswer =
        gojson::unmarshal(body).map_err(|err| err.wrap(query("JSON is invalid")))?;
    if !answer.errors.is_empty() {
        return Err(Error::new(query("returned errors")));
    }
    Ok(())
}

pub fn probe_skillogy(ctx: &Context, env: &Env) -> ProbeResult {
    if skillogy_disabled(env) {
        return ProbeResult::healthy("Skillogy disabled; filesystem fallback is active");
    }
    match published_port(env, "SKILLOGY_REST_PORT", DEFAULT_SKILLOGY_PORT) {
        Ok(port) => {
            let endpoint = format!("http://127.0.0.1:{port}/v1/health");
            probe_status(ctx, "Skillogy", &endpoint)
        }
        Err(err) => ProbeResult::failed(err),
    }
}

/// Checks the sandbox only when `SANDBOX_URL` names this machine.
pub fn probe_host_sandbox(ctx: &Context, env: &Env) -> Option<ProbeResult> {
    let url = match std::env::var_os("SANDBOX_URL") {
        Some(url) => url.to_string_lossy().into_owned(),
        None => config::get(env, "SANDBOX_URL", ""),
    };
    let url = url.trim();
    let local = ["http://127.0.0.1:", "http://localhost:"];
    if !local.iter().any(|prefix| url.starts_with(prefix)) {
        return None;
    }
    let endpoint = format!("{}/healthz", url.trim_end_matches('/'));
    Some(probe_status(ctx, "sandbox", &endpoint))
}

fn probe_status(ctx: &Context, what: &str, endpoint: &str) -> ProbeResult {
    match host_get(ctx, endpoint) {
        Ok((_, 200..=299)) => ProbeResult::healthy(format!("{what} healthy at {endpoint}")),
        Ok((_, status)) => {
            ProbeResult::failed(format!("{what} returned HTTP {status} ({endpoint})"))
        }
        Err(err) => ProbeResult::failed(format!("{what} request failed ({endpoint}): {err}")),
    }
}

fn host_get(ctx: &Context, endpoint: &str) -> Result<(Vec<u8>, u16)> {
    host_get_with_token(ctx, endpoint, "")
}

fn host_get_with_token(ctx: &Context, endpoint: &str, token: &str) -> Result<(Vec<u8>, u16)> {
    let request = with_token(Request::get(endpoint), token);
    let response = local_client().send(ctx, &request, MAX_PROTOCOL_BYTES + 1)?;
    let body = response.read_all()?;
    if body.len() > MAX_PROTOCOL_BYTES {
        return Err(Error::new(format!(
            "response exceeds {MAX_PROTOCOL_BYTES} bytes"
        )));
    }
    Ok((body.to_vec(), response.status))
}

fn neo4j_password(env: &Env) -> String {
    if let Some(password) = std::env::var_os("NEO4J_PASSWORD") {
        return password.to_string_lossy().into_owned();
    }
    let password = config::get(env, "NEO4J_PASSWORD", "");
    if !password.trim().is_empty() {
        return password.trim().to_string();
    }
    let password = config::get(env, "DECEPTICON_NEO4J_PASSWORD", "");
    password.trim().to_string()
}

fn skillogy_disabled(env: &Env) -> bool {
    const KEY: &str = "DECEPTICON_USE_SKILLOGY";
    let process = std::env::var_os(KEY).map(|value| value.to_string_lossy().into_owned());
    let value = process.or_else(|| env.get(KEY).cloned());
    value.is_some_and(|value| {
        let value = value.trim().to_lowercase();
        matches!(value.as_str(), "" | "0" | "false" | "no" | "off")
    })
}
