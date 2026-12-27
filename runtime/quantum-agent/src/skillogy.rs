//! The Skillogy skill graph: its builder, its REST service, and the agent tools
//! that use the service.

pub mod builder;
pub mod evaluation;
pub mod middleware;
pub mod service;

use std::sync::Arc;
use std::time::Duration;

use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use quantum_agent_harness::quantum_agent::pycompat::py_json_dumps;
use reqwest::StatusCode;
use serde_json::{Map, Value, json};

use crate::python_call::Args;
use crate::python_json::dumps_ascii;
use crate::python_tool::{python_error, truthy, type_name};
use crate::python_value::python_repr_str;
use crate::reporting::export::parse_json;

const DEFAULT_URL: &str = "http://skillogy:9100";
const TIMEOUT: Duration = Duration::from_secs(10);
const ERROR_BODY: usize = 500;
const FIND_DOC: &str = include_str!("skillogy/find_skill.txt");
const TRAVERSE_DOC: &str = "Variable-length BFS from a Skill seed along the relationship whitelist.\n\n``from_path`` is the canonical /skills/.../SKILL.md path of the\nstarting Skill. ``edge_types`` defaults to the spec-§5.7.2\nwhitelist (IN_PHASE, IMPLEMENTS, TAGGED, BELONGS_TO, RELATED_TO,\nHAS_TECHNIQUE, HAS_SUBTECHNIQUE). ``depth`` ≤ 5. Returns each\nneighbour's label, key, depth, and the edge-type chain that\nconnected it.";

/// A Python exception: class name and message.
#[derive(Debug)]
struct Raised(&'static str, String);

impl Raised {
    fn repr(&self) -> String {
        format!("{}({})", self.0, python_repr_str(&self.1))
    }

    fn is_value_error(&self) -> bool {
        matches!(self.0, "ValueError" | "JSONDecodeError")
    }
}

#[derive(Clone)]
pub struct SkillogyClient {
    http: reqwest::Client,
    base: String,
    api_key: Option<String>,
}

impl SkillogyClient {
    pub fn new(base_url: &str, api_key: Option<String>) -> Result<Self, Fail> {
        let http = reqwest::Client::builder()
            .connect_timeout(TIMEOUT)
            .read_timeout(TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|error| python_error("SkillogyClientError", error.to_string()))?;
        Ok(Self {
            http,
            base: base_url.trim_end_matches('/').into(),
            api_key: api_key.filter(|key| !key.is_empty()),
        })
    }

    /// Reads `DECEPTICON_SKILLOGY_URL` and `DECEPTICON_SKILLOGY_API_KEY`.
    pub fn from_env() -> Result<Self, Fail> {
        let url = std::env::var("DECEPTICON_SKILLOGY_URL").unwrap_or(DEFAULT_URL.into());
        Self::new(&url, std::env::var("DECEPTICON_SKILLOGY_API_KEY").ok())
    }

    /// Posts one query and gives the reply object; a 404 gives nothing.
    async fn post(
        &self,
        path: &str,
        payload: &Value,
    ) -> Result<Option<Map<String, Value>>, Raised> {
        let mut request = self.http.post(format!("{}{path}", self.base)).json(payload);
        if let Some(api_key) = &self.api_key {
            request = request.bearer_auth(api_key);
        }
        let response = request.send().await.map_err(transport_error)?;
        let status = response.status();
        let body = response.text().await.map_err(transport_error)?;
        if status.is_client_error() || status.is_server_error() {
            if status != StatusCode::NOT_FOUND {
                let body: String = body.chars().take(ERROR_BODY).collect();
                return Err(Raised(
                    "SkillogyClientError",
                    format!("POST {path} returned HTTP {}: {body}", status.as_u16()),
                ));
            }
            object(&parse(&body)?)?;
            return Ok(None);
        }
        object(&parse(&body)?).cloned().map(Some)
    }

    /// The list under `key` of the reply; a 404 gives none.
    async fn list(&self, path: &str, payload: &Value, key: &str) -> Result<Vec<Value>, Raised> {
        let reply = self.post(path, payload).await?;
        match reply.as_ref().and_then(|reply| reply.get(key)) {
            Some(rows) if truthy(rows) => rows_of(rows),
            _ => Ok(Vec::new()),
        }
    }
}

fn transport_error(error: reqwest::Error) -> Raised {
    if error.is_timeout() {
        let kind = if error.is_connect() {
            "ConnectTimeout"
        } else {
            "ReadTimeout"
        };
        return Raised(kind, "timed out".into());
    }
    let mut cause: &dyn std::error::Error = &error;
    while let Some(source) = cause.source() {
        cause = source;
    }
    let refused = cause
        .downcast_ref::<std::io::Error>()
        .and_then(std::io::Error::raw_os_error);
    let message = match refused {
        Some(code) => {
            let text = cause.to_string();
            let text = text.split(" (os error").next().unwrap_or("").to_owned();
            format!("[Errno {code}] {text}")
        }
        None => cause.to_string(),
    };
    if error.is_connect() {
        Raised("ConnectError", message)
    } else {
        Raised("RemoteProtocolError", message)
    }
}

fn parse(body: &str) -> Result<Value, Raised> {
    serde_json::from_str(body).map_err(|error| {
        let message = parse_json(body).err().unwrap_or_else(|| error.to_string());
        Raised("JSONDecodeError", message)
    })
}

fn object(value: &Value) -> Result<&Map<String, Value>, Raised> {
    value.as_object().ok_or_else(|| {
        Raised(
            "AttributeError",
            format!("'{}' object has no attribute 'get'", type_name(value)),
        )
    })
}

/// Python `list(value)`.
fn rows_of(value: &Value) -> Result<Vec<Value>, Raised> {
    match value {
        Value::Array(rows) => Ok(rows.clone()),
        Value::String(text) => Ok(text.chars().map(|ch| json!(ch.to_string())).collect()),
        Value::Object(map) => Ok(map.keys().map(|key| json!(key)).collect()),
        other => Err(Raised(
            "TypeError",
            format!("'{}' object is not iterable", type_name(other)),
        )),
    }
}

/// The skill path prefixes a role may see. The service enforces them.
#[derive(Clone)]
pub struct SkillScope(Vec<String>);

impl SkillScope {
    pub fn new(prefixes: Vec<String>, role: &str) -> Result<Self, Fail> {
        let allowed = |prefix: &String| {
            prefix.starts_with("/skills/")
                && prefix != "/skills/"
                && prefix.ends_with('/')
                && !prefix.contains("..")
        };
        if prefixes.is_empty() || !prefixes.iter().all(allowed) {
            return Err(python_error(
                "SkillogyScopeError",
                format!(
                    "Skillogy requires a nonempty restricted scope for {}",
                    python_repr_str(role)
                ),
            ));
        }
        Ok(Self(prefixes))
    }

    fn apply(&self, payload: &mut Value) {
        payload["allowed_path_prefixes"] = json!(self.0);
    }
}

async fn find(
    client: &SkillogyClient,
    scope: &SkillScope,
    args: &Map<String, Value>,
) -> Result<String, Fail> {
    let args = Args::new("find_skill", args);
    let mut payload = json!({"limit": args.integer("limit", 20)?});
    for name in ["query", "subdomain", "mitre_id", "tag", "tactic_id"] {
        if let Some(value) = args.optional_text(name)? {
            payload[name] = json!(value);
        }
    }
    scope.apply(&mut payload);
    let found = client.list("/v1/skills:find", &payload, "hits").await;
    Ok(match found.map_err(bad_request) {
        Ok(hits) => py_json_dumps(&json!({"count": hits.len(), "hits": hits})),
        Err(error) if error.is_value_error() => dumps_ascii(&json!({"error": error.1})),
        Err(error) => {
            dumps_ascii(&json!({"error": format!("find_skill failed: {}", error.repr())}))
        }
    })
}

/// A 400 reply names the missing filter, so it is reported without a wrapper.
fn bad_request(error: Raised) -> Raised {
    if error.0 == "SkillogyClientError" && error.1.contains("HTTP 400") {
        return Raised("ValueError", error.1);
    }
    error
}

async fn walk(
    client: &SkillogyClient,
    scope: &SkillScope,
    args: &Map<String, Value>,
) -> Result<String, Fail> {
    let args = Args::new("traverse", args);
    let mut payload = json!({
        "from_path": args.required("from_path")?,
        "depth": args.integer("depth", 2)?,
    });
    if let Some(edge_types) = args.optional_texts("edge_types")? {
        payload["edge_types"] = json!(edge_types);
    }
    scope.apply(&mut payload);
    Ok(
        match client.list("/v1/skills:traverse", &payload, "rows").await {
            Ok(rows) => py_json_dumps(&json!({"count": rows.len(), "rows": rows})),
            Err(error) => {
                dumps_ascii(&json!({"error": format!("traverse failed: {}", error.repr())}))
            }
        },
    )
}

/// `find_skill` and `traverse` limited to `scope`.
fn tools(client: SkillogyClient, scope: SkillScope) -> Vec<ToolRef> {
    let bound = Arc::new((client, scope));
    let optional = json!({"anyOf": [{"type": "string"}, {"type": "null"}], "default": null});
    let find_bound = bound.clone();
    let find_skill = tool_fn(
        "find_skill",
        FIND_DOC.trim_end(),
        json!({
            "type": "object",
            "properties": {
                "query": optional,
                "subdomain": optional,
                "mitre_id": optional,
                "tag": optional,
                "tactic_id": optional,
                "limit": {"type": "integer", "default": 20},
            },
        }),
        move |args, _| {
            let bound = find_bound.clone();
            async move { find(&bound.0, &bound.1, &args).await.map(Value::String) }
        },
    );
    let traverse = tool_fn(
        "traverse",
        TRAVERSE_DOC,
        json!({
            "type": "object",
            "properties": {
                "from_path": {"type": "string"},
                "edge_types": {
                    "anyOf": [
                        {"type": "array", "items": {"type": "string"}},
                        {"type": "null"},
                    ],
                    "default": null,
                },
                "depth": {"type": "integer", "default": 2},
            },
            "required": ["from_path"],
        }),
        move |args, _| {
            let bound = bound.clone();
            async move { walk(&bound.0, &bound.1, &args).await.map(Value::String) }
        },
    );
    vec![find_skill.into_ref(), traverse.into_ref()]
}

#[cfg(test)]
mod tests;
