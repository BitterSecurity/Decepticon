//! The read-only report behind `decepticon doctor --deep`.
//!
//! Port of `python -m decepticon.diagnostics`: which middleware slots resolve for
//! each role, and whether the knowledge graph, Skillogy and the sandbox answer.

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::io;
use std::time::Duration;

use futures::future::BoxFuture;
use quantum_agent_harness::prelude::Fail;
use serde_json::{Map, Value, json};

use crate::cli::Console;
use crate::cli::argparse::{Argument, Parser};
use crate::httpx::{Body, Client, Flavor, Options, header_list};
use crate::python_json::{loads_bytes, pretty};
use crate::python_object::Py;
use crate::python_tool::{python_error, strip};
use crate::python_urllib::{Call, failure, open};
use crate::python_value::{get_or, no_attribute};
use crate::reporting::kg::valid_engagement;
use crate::research::kg_compat::{ConnectConfig, connect_config, read_scope};
use crate::role_models::RoleModelCatalog;

type Env = BTreeMap<String, String>;
/// Reads the node count and the last change of an engagement.
type ReadScope = fn(ConnectConfig, String) -> BoxFuture<'static, Result<(i64, f64), String>>;

static PARSER: Parser = Parser {
    prog: "diagnostics",
    help: include_str!("diagnostics/help.txt"),
    arguments: &[Argument::option("engagement", &["--engagement"])],
    commands: None,
};
const SANDBOX_PATHS: [&str; 3] = ["/execute_tmux", "/upload_files", "/download_files"];

/// Prints the report, and gives 0 when every required component is healthy.
pub async fn run(args: &[String], console: &mut Console<'_>) -> io::Result<u8> {
    let read: ReadScope =
        |config, engagement| Box::pin(async move { read_scope(config, &engagement).await });
    run_with(args, console, read).await
}

async fn run_with(args: &[String], console: &mut Console<'_>, read: ReadScope) -> io::Result<u8> {
    let parsed = match console.parse(&PARSER, args)? {
        Ok(parsed) => parsed,
        Err(code) => return Ok(code),
    };
    let engagement = parsed.get("engagement").unwrap_or("diagnostics");
    if !valid_engagement(engagement) {
        let usage = PARSER.help.split("\n\n").next().unwrap_or_default();
        let prog = PARSER.prog;
        writeln!(
            console.err,
            "{usage}\n{prog}: error: invalid engagement label"
        )?;
        return Ok(2);
    }
    let env = console.env.clone().into_iter().collect();
    let report = report(&env, engagement, read).await;
    writeln!(console.out, "{}", pretty(&report))?;
    Ok(u8::from(!is_ok(&report)))
}

fn is_ok(status: &Value) -> bool {
    status["ok"] == true
}

fn status(ok: bool, detail: impl Into<String>) -> Value {
    json!({"ok": ok, "detail": detail.into()})
}

async fn report(env: &Env, engagement: &str, read: ReadScope) -> Value {
    let hitl = hitl_status(env);
    let fallback = fallback_status(env);
    let kg = kg_status(env, engagement, read).await;
    let skillogy = skillogy_status(env).await;
    let matrix = slot_matrix(&hitl, &fallback, &kg);
    json!({
        "ok": is_ok(&kg) && is_ok(&skillogy),
        "components": {
            "hitl": hitl,
            "model_fallback": fallback,
            "kg": kg,
            "skillogy": skillogy,
            "mcp_auth": mcp_status(env),
            "sandbox": sandbox_status(env).await,
        },
        "slot_matrix": matrix,
    })
}

fn enabled(env: &Env, name: &str) -> bool {
    env.get(name).is_some_and(|value| {
        let value = strip(value).to_lowercase();
        !matches!(value.as_str(), "" | "0" | "false" | "no" | "off")
    })
}

fn hitl_status(env: &Env) -> Value {
    if enabled(env, "DECEPTICON_HITL__ENABLED") {
        return status(true, "HITL approval middleware enabled");
    }
    status(
        false,
        "HITL disabled (DECEPTICON_HITL__ENABLED not set) — slot will be absent",
    )
}

/// The slots of each role, in the order of the contract. `autobot` exists only
/// in the Rust runtime and has none.
fn slots_per_role() -> Map<String, Value> {
    let contract: Value =
        serde_json::from_str(include_str!("../slot_contract.json")).unwrap_or_default();
    let roles = contract["roles"].as_object().cloned().unwrap_or_default();
    roles
        .into_iter()
        .filter(|(_, slots)| slots.as_array().is_some_and(|slots| !slots.is_empty()))
        .collect()
}

fn fallback_status(env: &Env) -> Value {
    let models = RoleModelCatalog::builtin().resolve(&|name| env.get(name).cloned());
    let models = match models {
        Ok(models) => models,
        Err(error) => return status(false, format!("model router unavailable: {error}")),
    };
    let count = |role: &str| models.get(role).map_or(0, |found| found.fallbacks.len());
    let roles: Map<_, _> = slots_per_role()
        .keys()
        .map(|role| (role.clone(), count(role).into()))
        .collect();
    let any = roles.values().any(|count| *count != 0);
    let mut report = if any {
        status(true, "fallback chains configured for at least one role")
    } else {
        status(
            false,
            "no fallback chains in the credential mapping — slot will be absent",
        )
    };
    report["roles"] = roles.into();
    report
}

async fn kg_status(env: &Env, engagement: &str, read: ReadScope) -> Value {
    let config = match connect_config(|name| env.get(name).cloned()) {
        Ok(config) => config,
        Err(error) => {
            let detail = format!("KG store not configured — slot will be absent: {error}");
            return status(false, detail);
        }
    };
    let (uri, database) = (config.0.clone(), config.3.clone());
    match read(config, engagement.to_owned()).await {
        Ok((nodes, revision)) => {
            let revision = revision as i64;
            let detail = format!(
                "KG store reachable at {uri} (database {database}); engagement {engagement}, \
                 revision rev-{engagement}-{revision}, nodes {nodes}"
            );
            json!({"ok": true, "detail": detail, "engagement": engagement, "scope_nodes": nodes})
        }
        Err(error) => status(
            false,
            format!("KG store configured at {uri} but unreachable: {error}"),
        ),
    }
}

async fn skillogy_status(env: &Env) -> Value {
    if !enabled(env, "DECEPTICON_USE_SKILLOGY") {
        return status(
            true,
            "Skillogy disabled — skills middleware filesystem fallback active",
        );
    }
    let url = env.get("DECEPTICON_SKILLOGY_URL");
    let url = url.map_or("http://skillogy:9100", String::as_str);
    let url = url.trim_end_matches('/');
    let call = Call {
        url: &format!("{url}/v1/health"),
        key: None,
        body: None,
        seconds: 5,
    };
    let error = match open(env, call).await {
        Ok(reply) if (200..300).contains(&reply.status) => {
            return status(true, format!("Skillogy at {url}: HTTP {}", reply.status));
        }
        Ok(reply) => format!("HTTP Error {}: {}", reply.status, reply.reason),
        Err(error) => failure(&error),
    };
    status(false, format!("Skillogy at {url} unreachable: {error}"))
}

fn mcp_status(env: &Env) -> Value {
    let token = env.get("DECEPTICON_MCP_TOKEN");
    let mode = if token.is_some_and(|token| !token.is_empty()) {
        "shared-secret"
    } else {
        "unauthenticated (loopback default)"
    };
    json!({"ok": true, "detail": format!("MCP bridge auth mode: {mode}"), "mode": mode})
}

async fn sandbox_status(env: &Env) -> Value {
    let url = env.get("SANDBOX_URL");
    let url = url.map_or("http://localhost:9999", String::as_str);
    match sandbox_ready(url.trim_end_matches('/')).await {
        Ok(true) => status(true, "HTTP sandbox live; tmux/file APIs advertised"),
        Ok(false) => status(
            false,
            "HTTP sandbox liveness or advertised capabilities incomplete",
        ),
        // Only the kind, because the text may show the address.
        Err(error) => {
            let detail = format!("HTTP sandbox probe failed ({})", error.kind());
            status(false, detail)
        }
    }
}

async fn sandbox_ready(url: &str) -> Result<bool, Fail> {
    let limit = Duration::from_secs(5);
    let options = Options {
        connect_timeout: limit,
        timeout: limit,
        verify: true,
        follow_redirects: false,
        flavor: Flavor::Sync,
    };
    let client = Client::with_env(options, Vec::new())?;
    let health = get(&client, &format!("{url}/healthz")).await?;
    let schema = get(&client, &format!("{url}/openapi.json")).await?;
    let paths = field(&schema, "paths", json!({}))?;
    if field(&health, "status", Value::Null)? != "ok" {
        return Ok(false);
    }
    for path in SANDBOX_PATHS {
        if !contains(&paths, path)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// The body of a 2xx reply.
async fn get(client: &Client, url: &str) -> Result<Vec<u8>, Fail> {
    let headers = header_list(&Py::None);
    let reply = client
        .request("GET", url, headers, Body::Raw(Vec::new()))
        .await?;
    if (200..300).contains(&reply.status) {
        return Ok(reply.content);
    }
    let message = format!("HTTP {}", reply.status);
    Err(python_error("HTTPStatusError", message))
}

/// Python `json.loads(body).get(name, default)`.
fn field(body: &[u8], name: &str, default: Value) -> Result<Value, Fail> {
    match loads_bytes(body)? {
        Value::Object(map) => Ok(get_or(&map, name, default)),
        other => Err(no_attribute(&other, "get")),
    }
}

/// Python `text in value`.
fn contains(value: &Value, text: &str) -> Result<bool, Fail> {
    match value {
        Value::Object(map) => Ok(map.contains_key(text)),
        Value::Array(items) => Ok(items.iter().any(|item| item == text)),
        Value::String(whole) => Ok(whole.contains(text)),
        _ => Err(python_error("TypeError", "argument is not iterable")),
    }
}

/// Which slots of each role resolve. Only three of them depend on conditions.
fn slot_matrix(hitl: &Value, fallback: &Value, kg: &Value) -> Value {
    let role = |role: &str, slots: &Value| {
        let mut resolved = Vec::new();
        let mut absent = Map::new();
        for slot in slots.as_array().into_iter().flatten() {
            let name = slot.as_str().unwrap_or_default();
            let (ok, detail) = match name {
                "hitl-approval" => (is_ok(hitl), &hitl["detail"]),
                "kg" => (is_ok(kg), &kg["detail"]),
                "model-fallback" => {
                    let count = fallback["roles"][role].as_u64();
                    (count.is_some_and(|count| count > 0), &Value::Null)
                }
                _ => (true, &Value::Null),
            };
            if ok {
                resolved.push(name);
            } else if name == "model-fallback" {
                let detail = "no resolved fallback chain for this role";
                absent.insert(name.into(), detail.into());
            } else {
                absent.insert(name.into(), detail.clone());
            }
        }
        json!({"resolved": resolved, "absent": absent})
    };
    slots_per_role()
        .iter()
        .map(|(name, slots)| (name.clone(), role(name, slots)))
        .collect::<Map<_, _>>()
        .into()
}
