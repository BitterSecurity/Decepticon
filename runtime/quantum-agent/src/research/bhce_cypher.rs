//! Unattached Quantum port of Python `bhce_cypher`.
//!
//! Role inventories do not register this tool. The call signs a BHCE
//! Community Edition Cypher POST and returns the same JSON envelopes or
//! raises as the Python tool.

use std::time::Duration;

use base64::{Engine, engine::general_purpose::STANDARD};
use hmac::{Hmac, Mac};
use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use reqwest::redirect::Policy;
use serde_json::{Value, json};
use sha2::Sha256;

const TOOL_NAME: &str = "bhce_cypher";
const TOOL_DOC: &str = "Run a Cypher query against the BHCE graph.\n\nPassthrough to ``POST /api/v2/graphs/cypher``.  BHCE enforces\nread-only by default; mutation requires\n``bhe_enable_cypher_mutations=true`` on the server side (off in\nour compose by design — see ADR-0005).\n\nArgs:\n    query: Cypher query string.\n    include_properties: Include node + edge property bags in the\n        response (default True).";
const CONFIG_ERROR: &str = "BHCE client could not be constructed from env";
const CONFIG_HINT: &str = "Set BHCE_URL, BHCE_TOKEN_ID, BHCE_TOKEN_KEY in the environment.  Provision the token via the BHCE UI (Admin → My Profile → API Keys) or via POST /api/v2/tokens with a JWT session.";
const AUTH_SCHEME: &str = "bhesignature";
const CYPHER_PATH: &str = "/api/v2/graphs/cypher";
const CYPHER_HTTP_ERROR: &str = "BHCE returned an error for the Cypher query";

type HmacSha256 = Hmac<Sha256>;

#[derive(Debug)]
enum ClientError {
    Config(String),
    Http { status_code: u16, body: Value },
    Transport(String),
    Decode(String),
}

struct BhceClient {
    base: String,
    token_id: Option<String>,
    token_key: Option<String>,
    http: reqwest::Client,
}

fn python_json(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_else(|_| "{\"error\":\"encode failed\"}".into())
}

fn config_envelope() -> String {
    python_json(&json!({"error": CONFIG_ERROR, "hint": CONFIG_HINT}))
}

fn query_required_envelope() -> String {
    python_json(&json!({"error": "query is required"}))
}

fn rfc3339_now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

fn request_uri(url: &str) -> String {
    let parsed = match reqwest::Url::parse(url) {
        Ok(parsed) => parsed,
        Err(_) => return "/".into(),
    };
    let path = if parsed.path().is_empty() {
        "/"
    } else {
        parsed.path()
    };
    match parsed.query() {
        Some(query) if !query.is_empty() => format!("{path}?{query}"),
        _ => path.to_owned(),
    }
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC-SHA256 accepts any key length");
    mac.update(data);
    mac.finalize().into_bytes().into()
}

pub fn sign_request(
    token_id: &str,
    token_secret: &str,
    method: &str,
    url: &str,
    body: &[u8],
    request_date: &str,
) -> (String, String, String) {
    let operation_key = hmac_sha256(
        token_secret.as_bytes(),
        format!("{}{}", method.to_uppercase(), request_uri(url)).as_bytes(),
    );
    let hour = request_date.get(..13).unwrap_or(request_date);
    let date_key = hmac_sha256(&operation_key, hour.as_bytes());
    let body_key = hmac_sha256(&date_key, body);
    (
        format!("{AUTH_SCHEME} {token_id}"),
        request_date.to_owned(),
        STANDARD.encode(body_key),
    )
}

fn python_ascii_json_string(value: &str) -> String {
    let mut out = String::from("\"");
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0C}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c if c.is_ascii() => out.push(c),
            c => {
                let mut buf = [0u16; 2];
                for unit in c.encode_utf16(&mut buf) {
                    out.push_str(&format!("\\u{unit:04x}"));
                }
            }
        }
    }
    out.push('"');
    out
}

fn cypher_request_body(query: &str, include_properties: bool) -> Vec<u8> {
    format!(
        "{{\"query\": {}, \"include_properties\": {}}}",
        python_ascii_json_string(query),
        if include_properties { "true" } else { "false" }
    )
    .into_bytes()
}

impl BhceClient {
    fn from_env() -> Result<Self, String> {
        let base = std::env::var("BHCE_URL").unwrap_or_default();
        let base = base.trim().trim_end_matches('/').to_owned();
        if base.is_empty() {
            return Err("BHCE_URL is required to construct BHCEClient".into());
        }
        let timeout_raw = std::env::var("BHCE_TIMEOUT").unwrap_or_else(|_| "30".into());
        let timeout_raw = timeout_raw.trim();
        let timeout_raw = if timeout_raw.is_empty() {
            "30"
        } else {
            timeout_raw
        };
        let timeout: f64 = timeout_raw
            .parse()
            .map_err(|_| format!("BHCE_TIMEOUT must be a number, got {timeout_raw:?}"))?;
        let mut builder = reqwest::Client::builder().redirect(Policy::none());
        if timeout.is_finite() && timeout >= 0.0 {
            builder = builder.timeout(Duration::from_secs_f64(timeout));
        }
        let http = builder.build().map_err(|error| error.to_string())?;
        Ok(Self {
            base,
            token_id: std::env::var("BHCE_TOKEN_ID")
                .ok()
                .filter(|value| !value.is_empty()),
            token_key: std::env::var("BHCE_TOKEN_KEY")
                .ok()
                .filter(|value| !value.is_empty()),
            http,
        })
    }

    async fn post_json(&self, path: &str, body: &[u8]) -> Result<Value, ClientError> {
        let url = format!("{}{path}", self.base);
        let (Some(token_id), Some(token_key)) = (&self.token_id, &self.token_key) else {
            return Err(ClientError::Config(
                "BHCE_TOKEN_ID and BHCE_TOKEN_KEY are required for signed requests".into(),
            ));
        };
        let request_date = rfc3339_now();
        let (authorization, request_date, signature) =
            sign_request(token_id, token_key, "POST", &url, body, &request_date);
        let response = self
            .http
            .post(&url)
            .header("Authorization", authorization)
            .header("RequestDate", request_date)
            .header("Signature", signature)
            .header("Content-Type", "application/json")
            .body(body.to_vec())
            .send()
            .await
            .map_err(|error| ClientError::Transport(error.to_string()))?;
        let status = response.status();
        let bytes = response
            .bytes()
            .await
            .map_err(|error| ClientError::Transport(error.to_string()))?;
        if status.as_u16() >= 400 {
            let body = serde_json::from_slice(&bytes)
                .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
            return Err(ClientError::Http {
                status_code: status.as_u16(),
                body,
            });
        }
        serde_json::from_slice(&bytes).map_err(|error| ClientError::Decode(error.to_string()))
    }
}

fn map_terminal_error(error: ClientError) -> Result<String, Fail> {
    match error {
        ClientError::Http { status_code, body } => Ok(python_json(&json!({
            "error": CYPHER_HTTP_ERROR,
            "status_code": status_code,
            "body": body
        }))),
        ClientError::Config(message) => Err(Fail::Py("BHCEConfigError", message)),
        ClientError::Transport(message) => Err(Fail::Py("HTTPError", message)),
        ClientError::Decode(message) => Err(Fail::Py("JSONDecodeError", message)),
    }
}

pub async fn bhce_cypher(query: &str, include_properties: bool) -> Result<String, Fail> {
    if query.trim().is_empty() {
        return Ok(query_required_envelope());
    }
    let client = match BhceClient::from_env() {
        Ok(client) => client,
        Err(_) => return Ok(config_envelope()),
    };
    let body = cypher_request_body(query, include_properties);
    match client.post_json(CYPHER_PATH, &body).await {
        Ok(payload) => Ok(python_json(&payload)),
        Err(error) => map_terminal_error(error),
    }
}

fn parse_args(args: &serde_json::Map<String, Value>) -> Result<(String, bool), Fail> {
    let query = match args.get("query") {
        Some(Value::String(query)) => query.clone(),
        Some(_) => {
            return Err(Fail::Py("ValidationError", "query must be a string".into()));
        }
        None => {
            return Err(Fail::Py("ValidationError", "query is required".into()));
        }
    };
    let include_properties = match args.get("include_properties") {
        None | Some(Value::Null) => true,
        Some(Value::Bool(value)) => *value,
        Some(_) => {
            return Err(Fail::Py(
                "ValidationError",
                "include_properties must be a boolean".into(),
            ));
        }
    };
    Ok((query, include_properties))
}

pub fn tool() -> ToolRef {
    tool_fn(
        TOOL_NAME,
        TOOL_DOC,
        json!({
            "type": "object",
            "properties": {
                "query": {"type": "string", "description": "Cypher query string."},
                "include_properties": {
                    "type": "boolean",
                    "description": "Include node + edge property bags in the response (default True).",
                    "default": true
                }
            },
            "required": ["query"]
        }),
        |args, _runtime| async move {
            let (query, include_properties) = parse_args(&args)?;
            bhce_cypher(&query, include_properties)
                .await
                .map(Value::String)
        },
    )
    .into_ref()
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use axum::{
        Json, Router,
        body::Bytes,
        http::{HeaderMap, StatusCode},
        routing::post,
    };
    use quantum_agent_harness::prelude::{
        BackendRef, GenericFakeChatModel, ModelInfo, StateBackend, messages,
    };
    use tokio::net::TcpListener;

    use super::*;
    use crate::roles;
    use crate::{AgentBuild, build_agent};

    struct EnvGuard {
        keys: Vec<(&'static str, Option<String>)>,
        _lock: std::sync::MutexGuard<'static, ()>,
    }

    impl EnvGuard {
        fn lock() -> Self {
            let lock = crate::research::lookup::BHCE_ENV_LOCK
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            let keys = [
                "BHCE_URL",
                "BHCE_TOKEN_ID",
                "BHCE_TOKEN_KEY",
                "BHCE_TIMEOUT",
            ]
            .into_iter()
            .map(|key| (key, std::env::var(key).ok()))
            .collect();
            Self { keys, _lock: lock }
        }

        fn set(&self, key: &str, value: &str) {
            unsafe { std::env::set_var(key, value) };
        }

        fn clear(&self, key: &str) {
            unsafe { std::env::remove_var(key) };
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            for (key, value) in &self.keys {
                match value {
                    Some(value) => unsafe { std::env::set_var(key, value) },
                    None => unsafe { std::env::remove_var(key) },
                }
            }
        }
    }

    fn signed(headers: &HeaderMap) -> bool {
        headers
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.starts_with("bhesignature "))
            && headers.get("requestdate").is_some()
            && headers.get("signature").is_some()
    }

    fn expected_config_envelope() -> String {
        python_json(&json!({"error": CONFIG_ERROR, "hint": CONFIG_HINT}))
    }

    #[test]
    fn sign_post_cypher_with_offset_tz_matches_go_reference() {
        let body = br#"{"query":"MATCH (n) RETURN n LIMIT 1","include_properties":true}"#;
        let (_, _, signature) = sign_request(
            "id-2",
            "test-secret-bbbb",
            "POST",
            "http://bhce.local/api/v2/graphs/cypher",
            body,
            "2026-06-05T07:00:00+09:00",
        );
        assert_eq!(signature, "9G0Uf1XQ5h0uKg0ebv/HkVMJyWQf9wkRlxltAZfn4c4=");
    }

    #[test]
    fn python_post_body_matches_json_dumps() {
        assert_eq!(
            String::from_utf8(cypher_request_body("MATCH (n) RETURN n LIMIT 1", true)).unwrap(),
            r#"{"query": "MATCH (n) RETURN n LIMIT 1", "include_properties": true}"#
        );
        assert_eq!(
            String::from_utf8(cypher_request_body("MATCH (n) RETURN count(n) AS c", false))
                .unwrap(),
            r#"{"query": "MATCH (n) RETURN count(n) AS c", "include_properties": false}"#
        );
        assert_eq!(
            String::from_utf8(cypher_request_body(
                "MATCH (n) WHERE n.name = '한글' RETURN n",
                true
            ))
            .unwrap(),
            r#"{"query": "MATCH (n) WHERE n.name = '\ud55c\uae00' RETURN n", "include_properties": true}"#
        );
    }

    #[tokio::test]
    async fn empty_query_returns_python_diagnostic_without_client() {
        let env = EnvGuard::lock();
        env.clear("BHCE_URL");
        assert_eq!(
            bhce_cypher("   ", true).await.unwrap(),
            query_required_envelope()
        );
        assert_eq!(
            bhce_cypher("", false).await.unwrap(),
            query_required_envelope()
        );
    }

    #[tokio::test]
    async fn missing_url_returns_python_diagnostic() {
        let env = EnvGuard::lock();
        env.clear("BHCE_URL");
        assert_eq!(
            bhce_cypher("MATCH (n) RETURN n", true).await.unwrap(),
            expected_config_envelope()
        );
    }

    #[tokio::test]
    async fn invalid_timeout_returns_same_config_envelope() {
        let env = EnvGuard::lock();
        env.set("BHCE_URL", "http://127.0.0.1:9");
        env.set("BHCE_TIMEOUT", "not-a-number");
        assert_eq!(
            bhce_cypher("MATCH (n) RETURN n", true).await.unwrap(),
            expected_config_envelope()
        );
    }

    #[tokio::test]
    async fn cypher_posts_signed_python_body_and_returns_graph() {
        let env = EnvGuard::lock();
        let seen = Arc::new(Mutex::new(None::<(bool, bool, String)>));
        let seen_clone = Arc::clone(&seen);
        let app = Router::new().route(
            CYPHER_PATH,
            post({
                let seen = Arc::clone(&seen_clone);
                move |headers: HeaderMap, body: Bytes| {
                    let seen = Arc::clone(&seen);
                    async move {
                        *seen.lock().unwrap() = Some((
                            signed(&headers),
                            headers
                                .get("content-type")
                                .and_then(|value| value.to_str().ok())
                                == Some("application/json"),
                            String::from_utf8_lossy(&body).into_owned(),
                        ));
                        Json(json!({"data": {"nodes": {}, "edges": [], "literals": [{"value": 42, "key": "c"}]}}))
                    }
                }
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        env.set("BHCE_URL", &format!("http://{addr}"));
        env.set("BHCE_TOKEN_ID", "tid");
        env.set("BHCE_TOKEN_KEY", "tkey");
        let payload: Value = serde_json::from_str(
            &bhce_cypher("MATCH (n) RETURN count(n) AS c", false)
                .await
                .unwrap(),
        )
        .unwrap();
        server.abort();
        assert_eq!(payload["data"]["literals"][0]["value"], 42);
        assert_eq!(
            seen.lock().unwrap().clone().unwrap(),
            (
                true,
                true,
                r#"{"query": "MATCH (n) RETURN count(n) AS c", "include_properties": false}"#
                    .into()
            )
        );
    }

    #[tokio::test]
    async fn omitted_include_properties_defaults_to_true() {
        let env = EnvGuard::lock();
        let seen = Arc::new(Mutex::new(String::new()));
        let seen_clone = Arc::clone(&seen);
        let app = Router::new().route(
            CYPHER_PATH,
            post({
                let seen = Arc::clone(&seen_clone);
                move |body: Bytes| {
                    let seen = Arc::clone(&seen);
                    async move {
                        *seen.lock().unwrap() = String::from_utf8_lossy(&body).into_owned();
                        Json(json!({"data": {"ok": true}}))
                    }
                }
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        env.set("BHCE_URL", &format!("http://{addr}"));
        env.set("BHCE_TOKEN_ID", "tid");
        env.set("BHCE_TOKEN_KEY", "tkey");
        let args = json!({"query": "MATCH (n) RETURN n"});
        let (query, include_properties) = parse_args(args.as_object().unwrap()).unwrap();
        let payload: Value =
            serde_json::from_str(&bhce_cypher(&query, include_properties).await.unwrap()).unwrap();
        server.abort();
        assert_eq!(payload["data"]["ok"], true);
        assert_eq!(
            *seen.lock().unwrap(),
            r#"{"query": "MATCH (n) RETURN n", "include_properties": true}"#
        );
    }

    #[tokio::test]
    async fn cypher_http_error_returns_python_envelope() {
        let env = EnvGuard::lock();
        let app = Router::new().route(
            CYPHER_PATH,
            post(|| async {
                (
                    StatusCode::BAD_REQUEST,
                    Json(json!({"http_status": 400, "errors": [{"message": "syntax error"}]})),
                )
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        env.set("BHCE_URL", &format!("http://{addr}"));
        env.set("BHCE_TOKEN_ID", "tid");
        env.set("BHCE_TOKEN_KEY", "tkey");
        let payload: Value =
            serde_json::from_str(&bhce_cypher("MATCH (n RETURN n", true).await.unwrap()).unwrap();
        server.abort();
        assert_eq!(payload["error"], CYPHER_HTTP_ERROR);
        assert_eq!(payload["status_code"], 400);
        assert_eq!(payload["body"]["errors"][0]["message"], "syntax error");
    }

    #[tokio::test]
    async fn missing_token_raises_config_error_like_python() {
        let env = EnvGuard::lock();
        env.set("BHCE_URL", "http://127.0.0.1:9");
        env.clear("BHCE_TOKEN_ID");
        env.clear("BHCE_TOKEN_KEY");
        match bhce_cypher("MATCH (n) RETURN n", true).await {
            Err(Fail::Py(kind, message)) => {
                assert_eq!(kind, "BHCEConfigError");
                assert!(message.contains("BHCE_TOKEN"));
            }
            other => panic!("expected BHCEConfigError, got {other:?}"),
        }
    }

    #[test]
    fn bhce_cypher_stays_off_live_role_inventories() {
        let backend: BackendRef = Arc::new(StateBackend);
        let roster = roles::builtin_roster();
        assert_eq!(roster.specs.len(), 23);
        for spec in roster.specs {
            let standard: Vec<_> = roles::standard_tools(&spec.name, &[], &[], &[], &backend)
                .iter()
                .map(|attached| attached.name().to_string())
                .collect();
            let selected: Vec<_> = roles::tools_for_role(&spec.name, &[], &[], &[], &backend)
                .iter()
                .map(|attached| attached.name().to_string())
                .collect();
            assert!(
                !standard.iter().any(|name| name == TOOL_NAME),
                "{} standard_tools attached {TOOL_NAME}",
                spec.name
            );
            assert!(
                !selected.iter().any(|name| name == TOOL_NAME),
                "{} tools_for_role attached {TOOL_NAME}",
                spec.name
            );
        }
    }

    #[tokio::test]
    async fn tool_call_path_returns_loopback_cypher() {
        let env = EnvGuard::lock();
        let app = Router::new().route(
            CYPHER_PATH,
            post(|headers: HeaderMap| async move {
                if !signed(&headers) {
                    return (
                        StatusCode::UNAUTHORIZED,
                        Json(json!({"error": "missing signature"})),
                    );
                }
                (
                    StatusCode::OK,
                    Json(json!({"data": {"literals": [{"value": 7, "key": "c"}]}})),
                )
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        env.set("BHCE_URL", &format!("http://{addr}"));
        env.set("BHCE_TOKEN_ID", "tid");
        env.set("BHCE_TOKEN_KEY", "tkey");
        let graph = build_agent(AgentBuild {
            model: Arc::new(GenericFakeChatModel::new([
                messages::ai(
                    "",
                    None,
                    &[messages::ToolCall::new(
                        TOOL_NAME,
                        json!({"query": "MATCH (n) RETURN count(n) AS c", "include_properties": false}),
                        "bhce-cypher-1",
                    )],
                ),
                json!("Done."),
            ])),
            role: "analyst".into(),
            system_prompt: "Query BHCE.".into(),
            backend: Arc::new(StateBackend) as BackendRef,
            subagents: vec![],
            tools: vec![tool()],
            model_info: ModelInfo::default(),
            step_budget: None,
            budget: None,
            sandbox_notification: None,
            model_override: None,
            run_controls: None,
        })
        .unwrap();
        let state = Arc::new(graph)
            .invoke(json!({"messages":[{"role":"user","content":"Query BHCE"}]}))
            .await
            .unwrap()
            .value;
        server.abort();
        let reply = state["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|message| {
                message.get("tool_call_id").and_then(Value::as_str) == Some("bhce-cypher-1")
            })
            .unwrap();
        let text = messages::content_text(reply);
        let reply = text
            .strip_prefix("<untrusted_tool_output>\n")
            .and_then(|value| value.strip_suffix("\n</untrusted_tool_output>"))
            .unwrap_or(&text);
        let payload: Value = serde_json::from_str(reply).unwrap();
        assert_eq!(payload["data"]["literals"][0]["value"], 7);
    }

    #[tokio::test]
    async fn connection_failure_fails_the_tool() {
        let env = EnvGuard::lock();
        env.set("BHCE_URL", "http://127.0.0.1:1");
        env.set("BHCE_TOKEN_ID", "tid");
        env.set("BHCE_TOKEN_KEY", "tkey");
        match bhce_cypher("MATCH (n) RETURN n", true).await {
            Err(Fail::Py(kind, _)) => assert_eq!(kind, "HTTPError"),
            other => panic!("expected HTTPError, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn success_with_non_json_body_fails_the_tool() {
        let env = EnvGuard::lock();
        let app = Router::new().route(CYPHER_PATH, post(|| async { "not-json" }));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        env.set("BHCE_URL", &format!("http://{addr}"));
        env.set("BHCE_TOKEN_ID", "tid");
        env.set("BHCE_TOKEN_KEY", "tkey");
        let result = bhce_cypher("MATCH (n) RETURN n", true).await;
        server.abort();
        match result {
            Err(Fail::Py(kind, _)) => assert_eq!(kind, "JSONDecodeError"),
            other => panic!("expected JSONDecodeError, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn http_text_error_body_stays_a_string() {
        let env = EnvGuard::lock();
        let app = Router::new().route(
            CYPHER_PATH,
            post(|| async { (StatusCode::BAD_GATEWAY, "bad gateway") }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        env.set("BHCE_URL", &format!("http://{addr}"));
        env.set("BHCE_TOKEN_ID", "tid");
        env.set("BHCE_TOKEN_KEY", "tkey");
        let payload: Value =
            serde_json::from_str(&bhce_cypher("MATCH (n) RETURN n", true).await.unwrap()).unwrap();
        server.abort();
        assert_eq!(payload["error"], CYPHER_HTTP_ERROR);
        assert_eq!(payload["status_code"], 502);
        assert_eq!(payload["body"], "bad gateway");
    }
}
