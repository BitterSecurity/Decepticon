use std::sync::{Arc, Mutex};

use axum::{
    Json, Router,
    body::Bytes,
    http::{HeaderMap, StatusCode},
    routing::post,
};
use decepticon_quantum_runtime::research::lookup::bhce_cypher;
use decepticon_quantum_runtime::roles;
use decepticon_quantum_runtime::{AgentBuild, build_agent};
use quantum_agent_harness::prelude::{
    BackendRef, Fail, GenericFakeChatModel, ModelInfo, StateBackend, messages,
};
use serde_json::{Value, json};
use tokio::net::TcpListener;

static ENV_LOCK: Mutex<()> = Mutex::new(());

struct EnvGuard {
    keys: Vec<(&'static str, Option<String>)>,
    _lock: std::sync::MutexGuard<'static, ()>,
}

impl EnvGuard {
    fn lock() -> Self {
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

#[tokio::test]
async fn empty_query_matches_python_without_env() {
    let env = EnvGuard::lock();
    env.clear("BHCE_URL");
    let payload: Value =
        serde_json::from_str(&bhce_cypher::bhce_cypher("   ", true).await.unwrap()).unwrap();
    assert_eq!(payload["error"], "query is required");
}

#[tokio::test]
async fn missing_url_matches_python_config_envelope() {
    let env = EnvGuard::lock();
    env.clear("BHCE_URL");
    let payload: Value = serde_json::from_str(
        &bhce_cypher::bhce_cypher("MATCH (n) RETURN n", true)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        payload["error"],
        "BHCE client could not be constructed from env"
    );
    assert!(payload["hint"].as_str().unwrap().contains("BHCE_URL"));
}

#[tokio::test]
async fn loopback_posts_python_body_and_returns_graph() {
    let env = EnvGuard::lock();
    let seen = Arc::new(Mutex::new(None::<(bool, bool, String)>));
    let seen_clone = Arc::clone(&seen);
    let app = Router::new().route(
        "/api/v2/graphs/cypher",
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
                    Json(json!({"data": {"literals": [{"value": 42, "key": "c"}]}}))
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
        &bhce_cypher::bhce_cypher("MATCH (n) RETURN count(n) AS c", false)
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
            r#"{"query": "MATCH (n) RETURN count(n) AS c", "include_properties": false}"#.into()
        )
    );
}

#[tokio::test]
async fn cypher_http_error_matches_python_envelope() {
    let env = EnvGuard::lock();
    let app = Router::new().route(
        "/api/v2/graphs/cypher",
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
    let payload: Value = serde_json::from_str(
        &bhce_cypher::bhce_cypher("MATCH (n RETURN n", true)
            .await
            .unwrap(),
    )
    .unwrap();
    server.abort();
    assert_eq!(
        payload["error"],
        "BHCE returned an error for the Cypher query"
    );
    assert_eq!(payload["status_code"], 400);
    assert_eq!(payload["body"]["errors"][0]["message"], "syntax error");
}

#[tokio::test]
async fn missing_token_raises_bhce_config_error() {
    let env = EnvGuard::lock();
    env.set("BHCE_URL", "http://127.0.0.1:9");
    env.clear("BHCE_TOKEN_ID");
    env.clear("BHCE_TOKEN_KEY");
    match bhce_cypher::bhce_cypher("MATCH (n) RETURN n", true).await {
        Err(Fail::Py(kind, message)) => {
            assert_eq!(kind, "BHCEConfigError");
            assert!(message.contains("BHCE_TOKEN"));
        }
        other => panic!("expected BHCEConfigError, got {other:?}"),
    }
}

#[test]
fn stays_off_live_role_inventories() {
    let backend: BackendRef = Arc::new(StateBackend);
    let roster = roles::builtin_roster();
    assert_eq!(roster.specs.len(), 23);
    for spec in roster.specs {
        let names: Vec<_> = roles::tools_for_role(&spec.name, &[], &[], &[], &backend)
            .iter()
            .map(|attached| attached.name().to_string())
            .collect();
        assert!(
            !names.iter().any(|name| name == "bhce_cypher"),
            "{} attached bhce_cypher",
            spec.name
        );
    }
}

#[tokio::test]
async fn tool_call_path_returns_loopback_cypher() {
    let env = EnvGuard::lock();
    let app = Router::new().route(
        "/api/v2/graphs/cypher",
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
                    "bhce_cypher",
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
        tools: vec![bhce_cypher::tool()],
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
