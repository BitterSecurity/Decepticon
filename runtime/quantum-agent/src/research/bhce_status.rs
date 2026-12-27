//! Unattached Quantum port of Python `bhce_status`.
//!
//! Role inventories do not register this tool. The probe signs BHCE
//! Community Edition requests and reports version plus the token principal.

use std::time::Duration;

use base64::{Engine, engine::general_purpose::STANDARD};
use hmac::{Hmac, Mac};
use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use reqwest::redirect::Policy;
use serde_json::{Value, json};
use sha2::Sha256;

const TOOL_NAME: &str = "bhce_status";
const TOOL_DOC: &str = "Probe the BHCE sidecar — verifies version, auth, and self.\n\nReturns a JSON blob with the BHCE server version and the principal\nbehind the configured HMAC token.  Use this when the agent needs to\nconfirm the BHCE plane is healthy before issuing queries.";
const CONFIG_ERROR: &str = "BHCE client could not be constructed from env";
const CONFIG_HINT: &str = "Set BHCE_URL, BHCE_TOKEN_ID, BHCE_TOKEN_KEY in the environment.  Provision the token via the BHCE UI (Admin → My Profile → API Keys) or via POST /api/v2/tokens with a JWT session.";
const AUTH_SCHEME: &str = "bhesignature";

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

    async fn get_json(&self, path: &str) -> Result<Value, ClientError> {
        let url = format!("{}{path}", self.base);
        let (Some(token_id), Some(token_key)) = (&self.token_id, &self.token_key) else {
            return Err(ClientError::Config(
                "BHCE_TOKEN_ID and BHCE_TOKEN_KEY are required for signed requests".into(),
            ));
        };
        let request_date = rfc3339_now();
        let (authorization, request_date, signature) =
            sign_request(token_id, token_key, "GET", &url, b"", &request_date);
        let response = self
            .http
            .get(&url)
            .header("Authorization", authorization)
            .header("RequestDate", request_date)
            .header("Signature", signature)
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
            "error": "BHCE HTTP error",
            "status_code": status_code,
            "body": body
        }))),
        ClientError::Config(message) => Err(Fail::Py("BHCEConfigError", message)),
        ClientError::Transport(message) => Err(Fail::Py("HTTPError", message)),
        ClientError::Decode(message) => Err(Fail::Py("JSONDecodeError", message)),
    }
}

pub async fn bhce_status() -> Result<String, Fail> {
    let client = match BhceClient::from_env() {
        Ok(client) => client,
        Err(_) => return Ok(config_envelope()),
    };
    let version = match client.get_json("/api/version").await {
        Ok(version) => version,
        Err(error) => return map_terminal_error(error),
    };
    match client.get_json("/api/v2/self").await {
        Ok(principal) => Ok(python_json(&json!({"version": version, "self": principal}))),
        Err(ClientError::Http { status_code, body }) => Ok(python_json(&json!({
            "version": version,
            "self_error": {"status_code": status_code, "body": body}
        }))),
        Err(error) => map_terminal_error(error),
    }
}

pub fn tool() -> ToolRef {
    tool_fn(
        TOOL_NAME,
        TOOL_DOC,
        json!({"type": "object", "properties": {}, "required": []}),
        |_args, _runtime| async move { bhce_status().await.map(Value::String) },
    )
    .into_ref()
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::{Arc, Mutex};

    use axum::{
        Json, Router,
        http::{HeaderMap, StatusCode},
        routing::get,
    };
    use quantum_agent_harness::prelude::{
        BackendRef, GenericFakeChatModel, ModelInfo, StateBackend, messages,
    };
    use tokio::net::TcpListener;

    use super::*;
    use crate::roles;
    use crate::{AgentBuild, build_agent};

    /// `bhce_cypher` tests use this guard too, because they set the same variables.
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    pub(crate) struct EnvGuard {
        keys: Vec<(&'static str, Option<String>)>,
        _lock: std::sync::MutexGuard<'static, ()>,
    }

    impl EnvGuard {
        pub(crate) fn lock() -> Self {
            let lock = ENV_LOCK.lock().unwrap_or_else(|poison| poison.into_inner());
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

        pub(crate) fn set(&self, key: &str, value: &str) {
            unsafe { std::env::set_var(key, value) };
        }

        pub(crate) fn clear(&self, key: &str) {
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

    async fn spawn_bhce(self_status: StatusCode) -> (String, tokio::task::JoinHandle<()>) {
        let app = Router::new()
            .route(
                "/api/version",
                get(|headers: HeaderMap| async move {
                    if !signed(&headers) {
                        return (
                            StatusCode::UNAUTHORIZED,
                            Json(json!({"error": "missing signature"})),
                        );
                    }
                    (
                        StatusCode::OK,
                        Json(json!({"data": {"server_version": "v9.2.2", "product_edition": "community"}})),
                    )
                }),
            )
            .route(
                "/api/v2/self",
                get(move |headers: HeaderMap| async move {
                    if !signed(&headers) {
                        return (
                            StatusCode::UNAUTHORIZED,
                            Json(json!({"error": "missing signature"})),
                        );
                    }
                    if self_status != StatusCode::OK {
                        return (
                            self_status,
                            Json(json!({"http_status": self_status.as_u16(), "errors": [{"message": "denied"}]})),
                        );
                    }
                    (
                        StatusCode::OK,
                        Json(json!({"data": {"id": "u-1", "principal_name": "admin"}})),
                    )
                }),
            );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (format!("http://{addr}"), handle)
    }

    async fn spawn_version_error() -> (String, tokio::task::JoinHandle<()>) {
        let app = Router::new().route(
            "/api/version",
            get(|| async {
                (
                    StatusCode::BAD_GATEWAY,
                    Json(json!({"error": "sidecar down"})),
                )
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (format!("http://{addr}"), handle)
    }

    #[test]
    fn sign_empty_get_self_matches_go_reference() {
        let (_, _, signature) = sign_request(
            "my-id",
            "test-secret-aaaa",
            "GET",
            "http://bhce.local/api/v2/self",
            b"",
            "2026-06-05T07:00:00Z",
        );
        assert_eq!(signature, "Ppy6aC4h43xQOxf9TwE/wPFnFU5oU/imtIIZXI3m0NI=");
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
    fn sign_empty_post_negative_offset_matches_go_reference() {
        let (_, _, signature) = sign_request(
            "id-3",
            "another-secret",
            "POST",
            "http://bhce.local/api/v2/file-upload/42/end",
            b"",
            "2026-01-15T23:59:59-05:00",
        );
        assert_eq!(signature, "CPaTRCh7gZf+z0hsYRMV8CHDjIKvIXnl0kzmKVcUjuA=");
    }

    #[test]
    fn sign_version_path_matches_measured_vector() {
        let (_, _, signature) = sign_request(
            "tid",
            "tkey",
            "GET",
            "http://bhce.local:8080/api/version",
            b"",
            "2026-06-05T07:00:00Z",
        );
        assert_eq!(signature, "6kxlCFhpsrXYC4fZuV1cmpVK/82OTtc7Cj2BH9u69A0=");
    }

    #[test]
    fn sign_truncates_datetime_to_hour_for_signature_only() {
        let first = sign_request("id", "s", "GET", "http://h/p", b"", "2026-06-05T07:00:00Z");
        let second = sign_request("id", "s", "GET", "http://h/p", b"", "2026-06-05T07:59:59Z");
        assert_eq!(first.2, second.2);
        assert_ne!(first.1, second.1);
    }

    #[test]
    fn sign_includes_query_string_in_signature() {
        let without_query = sign_request(
            "id",
            "s",
            "GET",
            "http://h/api/v2/self",
            b"",
            "2026-06-05T07:00:00Z",
        )
        .2;
        let with_query = sign_request(
            "id",
            "s",
            "GET",
            "http://h/api/v2/self?a=1&b=2",
            b"",
            "2026-06-05T07:00:00Z",
        )
        .2;
        assert_ne!(without_query, with_query);
    }

    fn expected_config_envelope() -> String {
        python_json(&json!({"error": CONFIG_ERROR, "hint": CONFIG_HINT}))
    }

    #[tokio::test]
    async fn missing_url_returns_python_diagnostic() {
        let env = EnvGuard::lock();
        env.clear("BHCE_URL");
        assert_eq!(bhce_status().await.unwrap(), expected_config_envelope());
    }

    #[tokio::test]
    async fn invalid_timeout_returns_same_config_envelope() {
        let env = EnvGuard::lock();
        env.set("BHCE_URL", "http://127.0.0.1:9");
        env.set("BHCE_TIMEOUT", "not-a-number");
        assert_eq!(bhce_status().await.unwrap(), expected_config_envelope());
    }

    #[tokio::test]
    async fn status_returns_version_and_self_from_loopback() {
        let env = EnvGuard::lock();
        let seen = Arc::new(Mutex::new(Vec::<(String, bool, bool)>::new()));
        let seen_clone = Arc::clone(&seen);
        let app = Router::new()
            .route(
                "/api/version",
                get({
                    let seen = Arc::clone(&seen_clone);
                    move |headers: HeaderMap| {
                        let seen = Arc::clone(&seen);
                        async move {
                            seen.lock().unwrap().push((
                                "/api/version".into(),
                                signed(&headers),
                                headers.get("content-type").is_some(),
                            ));
                            Json(json!({"data": {"server_version": "v9.2.2", "product_edition": "community"}}))
                        }
                    }
                }),
            )
            .route(
                "/api/v2/self",
                get({
                    let seen = Arc::clone(&seen_clone);
                    move |headers: HeaderMap| {
                        let seen = Arc::clone(&seen);
                        async move {
                            seen.lock().unwrap().push((
                                "/api/v2/self".into(),
                                signed(&headers),
                                headers.get("content-type").is_some(),
                            ));
                            Json(json!({"data": {"id": "u-1", "principal_name": "admin"}}))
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
        let payload: Value = serde_json::from_str(&bhce_status().await.unwrap()).unwrap();
        server.abort();
        assert_eq!(payload["version"]["data"]["server_version"], "v9.2.2");
        assert_eq!(payload["self"]["data"]["principal_name"], "admin");
        assert_eq!(
            *seen.lock().unwrap(),
            vec![
                ("/api/version".into(), true, false),
                ("/api/v2/self".into(), true, false)
            ]
        );
    }

    #[tokio::test]
    async fn self_http_error_keeps_version() {
        let env = EnvGuard::lock();
        let (url, server) = spawn_bhce(StatusCode::FORBIDDEN).await;
        env.set("BHCE_URL", &url);
        env.set("BHCE_TOKEN_ID", "tid");
        env.set("BHCE_TOKEN_KEY", "tkey");
        let payload: Value = serde_json::from_str(&bhce_status().await.unwrap()).unwrap();
        server.abort();
        assert_eq!(payload["version"]["data"]["server_version"], "v9.2.2");
        assert_eq!(payload["self_error"]["status_code"], 403);
        assert_eq!(payload["self_error"]["body"]["http_status"], 403);
    }

    #[tokio::test]
    async fn version_http_error_returns_python_envelope() {
        let env = EnvGuard::lock();
        let (url, server) = spawn_version_error().await;
        env.set("BHCE_URL", &url);
        env.set("BHCE_TOKEN_ID", "tid");
        env.set("BHCE_TOKEN_KEY", "tkey");
        let payload: Value = serde_json::from_str(&bhce_status().await.unwrap()).unwrap();
        server.abort();
        assert_eq!(payload["error"], "BHCE HTTP error");
        assert_eq!(payload["status_code"], 502);
        assert_eq!(payload["body"]["error"], "sidecar down");
    }

    #[tokio::test]
    async fn missing_token_raises_config_error_like_python() {
        let env = EnvGuard::lock();
        env.set("BHCE_URL", "http://127.0.0.1:9");
        env.clear("BHCE_TOKEN_ID");
        env.clear("BHCE_TOKEN_KEY");
        match bhce_status().await {
            Err(Fail::Py(kind, message)) => {
                assert_eq!(kind, "BHCEConfigError");
                assert!(message.contains("BHCE_TOKEN"));
            }
            other => panic!("expected BHCEConfigError, got {other:?}"),
        }
    }

    #[test]
    fn bhce_status_stays_off_live_role_inventories() {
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
    async fn tool_call_path_returns_loopback_status() {
        let env = EnvGuard::lock();
        let (url, server) = spawn_bhce(StatusCode::OK).await;
        env.set("BHCE_URL", &url);
        env.set("BHCE_TOKEN_ID", "tid");
        env.set("BHCE_TOKEN_KEY", "tkey");
        let graph = build_agent(AgentBuild {
            model: Arc::new(GenericFakeChatModel::new([
                messages::ai(
                    "",
                    None,
                    &[messages::ToolCall::new(
                        TOOL_NAME,
                        json!({}),
                        "bhce-status-1",
                    )],
                ),
                json!("Done."),
            ])),
            role: "analyst".into(),
            system_prompt: "Probe BHCE.".into(),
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
            .invoke(json!({"messages":[{"role":"user","content":"Probe BHCE"}]}))
            .await
            .unwrap()
            .value;
        server.abort();
        let reply = state["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|message| {
                message.get("tool_call_id").and_then(Value::as_str) == Some("bhce-status-1")
            })
            .unwrap();
        let text = messages::content_text(reply);
        let reply = text
            .strip_prefix("<untrusted_tool_output>\n")
            .and_then(|value| value.strip_suffix("\n</untrusted_tool_output>"))
            .unwrap_or(&text);
        let payload: Value = serde_json::from_str(reply).unwrap();
        assert_eq!(payload["version"]["data"]["server_version"], "v9.2.2");
        assert_eq!(payload["self"]["data"]["principal_name"], "admin");
    }

    #[tokio::test]
    async fn connection_failure_fails_the_tool() {
        let env = EnvGuard::lock();
        env.set("BHCE_URL", "http://127.0.0.1:1");
        env.set("BHCE_TOKEN_ID", "tid");
        env.set("BHCE_TOKEN_KEY", "tkey");
        match bhce_status().await {
            Err(Fail::Py(kind, _)) => assert_eq!(kind, "HTTPError"),
            other => panic!("expected HTTPError, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn success_with_non_json_body_fails_the_tool() {
        let env = EnvGuard::lock();
        let app = Router::new().route("/api/version", get(|| async { "not-json" }));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        env.set("BHCE_URL", &format!("http://{addr}"));
        env.set("BHCE_TOKEN_ID", "tid");
        env.set("BHCE_TOKEN_KEY", "tkey");
        let result = bhce_status().await;
        server.abort();
        match result {
            Err(Fail::Py(kind, _)) => assert_eq!(kind, "JSONDecodeError"),
            other => panic!("expected JSONDecodeError, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn version_text_error_body_stays_a_string() {
        let env = EnvGuard::lock();
        let app = Router::new().route(
            "/api/version",
            get(|| async { (StatusCode::BAD_GATEWAY, "bad gateway") }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        env.set("BHCE_URL", &format!("http://{addr}"));
        env.set("BHCE_TOKEN_ID", "tid");
        env.set("BHCE_TOKEN_KEY", "tkey");
        let payload: Value = serde_json::from_str(&bhce_status().await.unwrap()).unwrap();
        server.abort();
        assert_eq!(payload["error"], "BHCE HTTP error");
        assert_eq!(payload["status_code"], 502);
        assert_eq!(payload["body"], "bad gateway");
    }
}
