use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    routing::{get, post},
};
use quantum_agent_harness::agents::{AgentOpts, create_quantum_agent};
use quantum_agent_harness::prelude::*;
use quantum_agent_harness::quantum_agent::checkpoint::value::BoxFut;
use quantum_agent_harness::quantum_agent_llm::chat_model::ModelRequest;
use quantum_agent_harness::quantum_agent_llm::openai::Streaming;
use serde_json::json;

use crate::budget::{BudgetLimits, BudgetMiddleware};

struct MockProxy {
    spend: f64,
    spend_unavailable: bool,
    inventory_calls: AtomicUsize,
    spend_calls: AtomicUsize,
    completions: Mutex<Vec<Value>>,
}

fn authorized(headers: &HeaderMap) -> bool {
    headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        == Some("Bearer local-test-key")
}

async fn model_info(
    State(proxy): State<Arc<MockProxy>>,
    headers: HeaderMap,
) -> (StatusCode, Json<Value>) {
    if !authorized(&headers) {
        return (StatusCode::UNAUTHORIZED, Json(json!({})));
    }
    proxy.inventory_calls.fetch_add(1, Ordering::SeqCst);
    (
        StatusCode::OK,
        Json(json!({"data":[
            {"model_name":"priced/primary","model_info":{"input_cost_per_token":0.000001,"output_cost_per_token":0.000002}},
            {"model_name":"unpriced/fallback","model_info":{"input_cost_per_token":0,"output_cost_per_token":0}}
        ]})),
    )
}

async fn spend_tags(
    State(proxy): State<Arc<MockProxy>>,
    headers: HeaderMap,
) -> (StatusCode, Json<Value>) {
    if !authorized(&headers) {
        return (StatusCode::UNAUTHORIZED, Json(json!({})));
    }
    proxy.spend_calls.fetch_add(1, Ordering::SeqCst);
    if proxy.spend_unavailable {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error":"spend unavailable"})),
        );
    }
    (
        StatusCode::OK,
        Json(json!([
            {"individual_request_tag":"engagement:default-engagement","total_spend":proxy.spend},
            {"individual_request_tag":"agent:default-engagement:recon","total_spend":0.0}
        ])),
    )
}

async fn chat_completion(
    State(proxy): State<Arc<MockProxy>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    if !authorized(&headers) {
        return (StatusCode::UNAUTHORIZED, Json(json!({})));
    }
    proxy.completions.lock().await.push(body);
    (
        StatusCode::OK,
        Json(json!({
            "id":"chatcmpl-budget-test",
            "object":"chat.completion",
            "created":0,
            "model":"priced/primary",
            "choices":[{"index":0,"message":{"role":"assistant","content":"done"},"finish_reason":"stop"}],
            "usage":{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2}
        })),
    )
}

async fn mock_proxy(
    spend: f64,
    spend_unavailable: bool,
) -> (String, Arc<MockProxy>, tokio::task::JoinHandle<()>) {
    let proxy = Arc::new(MockProxy {
        spend,
        spend_unavailable,
        inventory_calls: AtomicUsize::new(0),
        spend_calls: AtomicUsize::new(0),
        completions: Mutex::new(Vec::new()),
    });
    let app = Router::new()
        .route("/model/info", get(model_info))
        .route("/spend/tags", get(spend_tags))
        .route("/v1/chat/completions", post(chat_completion))
        .with_state(proxy.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock proxy");
    let base = format!("http://{}/v1", listener.local_addr().expect("mock address"));
    let server =
        tokio::spawn(async move { axum::serve(listener, app).await.expect("mock server") });
    (base, proxy, server)
}

struct CountingModel {
    calls: Arc<AtomicUsize>,
    settings: Arc<Mutex<Vec<serde_json::Map<String, Value>>>>,
}

impl ChatModel for CountingModel {
    fn invoke(&self, request: ModelRequest) -> BoxFut<Result<Value, Fail>> {
        let calls = self.calls.clone();
        let settings = self.settings.clone();
        Box::pin(async move {
            calls.fetch_add(1, Ordering::SeqCst);
            settings.lock().await.push(request.bind_kwargs);
            Ok(messages::ai("done", None, &[]))
        })
    }
}

#[tokio::test]
async fn priced_route_reads_real_mock_spend_and_blocks_at_cap() {
    let temp = tempfile::tempdir().expect("key directory");
    let key_file = temp.path().join("proxy-key");
    std::fs::write(&key_file, "local-test-key\n").expect("key file");
    let (base, proxy, server) = mock_proxy(10.0, false).await;
    let source = ProxyBudgetClient::new(&base, key_file).expect("budget source");
    let model_calls = Arc::new(AtomicUsize::new(0));
    let settings = Arc::new(Mutex::new(Vec::new()));
    let graph = create_quantum_agent(
        Arc::new(CountingModel {
            calls: model_calls.clone(),
            settings,
        }),
        AgentOpts {
            name: Some("recon".into()),
            middleware: vec![Arc::new(BudgetMiddleware::new(
                BudgetLimits::new(10.0, 0.0, 0.7, 5.0),
                "recon".into(),
                "priced/primary".into(),
                vec![],
                source.spend_reader(),
                source.pricing_verifier(),
            ))],
            ..Default::default()
        },
    )
    .expect("budget graph");
    let graph = Arc::new(graph);
    let error = graph
        .invoke(json!({"messages":[{"role":"user","content":"continue"}]}))
        .await
        .expect_err("spend at cap blocks model");
    assert!(format!("{error}").contains("Budget exceeded"));
    assert_eq!(model_calls.load(Ordering::SeqCst), 0);
    assert_eq!(proxy.inventory_calls.load(Ordering::SeqCst), 1);
    assert_eq!(proxy.spend_calls.load(Ordering::SeqCst), 1);
    server.abort();
}

#[tokio::test]
#[ignore = "requires a running LiteLLM proxy with a priced budget-smoke route and recorded spend"]
async fn live_litellm_spend_blocks_at_cap() {
    let base = std::env::var("DECEPTICON_TEST_BUDGET_PROXY_URL")
        .expect("set DECEPTICON_TEST_BUDGET_PROXY_URL to the isolated LiteLLM /v1 URL");
    let key_file = std::env::var("DECEPTICON_TEST_BUDGET_PROXY_KEY_FILE")
        .expect("set DECEPTICON_TEST_BUDGET_PROXY_KEY_FILE to its key file");
    let source = ProxyBudgetClient::new(&base, key_file.into()).expect("budget source");
    let spend = (source.spend_reader())("engagement:default-engagement".into())
        .await
        .expect("live spend query");
    assert!(
        spend >= 0.0009,
        "expected recorded LiteLLM spend, got {spend}"
    );

    let model_calls = Arc::new(AtomicUsize::new(0));
    let graph = create_quantum_agent(
        Arc::new(CountingModel {
            calls: model_calls.clone(),
            settings: Arc::new(Mutex::new(Vec::new())),
        }),
        AgentOpts {
            name: Some("recon".into()),
            middleware: vec![Arc::new(BudgetMiddleware::new(
                BudgetLimits::new(0.0008, 0.0, 0.7, 5.0),
                "recon".into(),
                "budget-smoke".into(),
                vec![],
                source.spend_reader(),
                source.pricing_verifier(),
            ))],
            ..Default::default()
        },
    )
    .expect("budget graph");
    let error = Arc::new(graph)
        .invoke(json!({"messages":[{"role":"user","content":"continue"}]}))
        .await
        .expect_err("recorded spend above cap blocks the model");
    assert!(format!("{error}").contains("Budget exceeded"));
    assert_eq!(model_calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn priced_route_below_cap_tags_the_model_request() {
    let temp = tempfile::tempdir().expect("key directory");
    let key_file = temp.path().join("proxy-key");
    std::fs::write(&key_file, "local-test-key").expect("key file");
    let (base, proxy, server) = mock_proxy(2.0, false).await;
    let source = ProxyBudgetClient::new(&base, key_file).expect("budget source");
    let model_calls = Arc::new(AtomicUsize::new(0));
    let settings = Arc::new(Mutex::new(Vec::new()));
    let graph = create_quantum_agent(
        Arc::new(CountingModel {
            calls: model_calls.clone(),
            settings: settings.clone(),
        }),
        AgentOpts {
            name: Some("recon".into()),
            middleware: vec![Arc::new(BudgetMiddleware::new(
                BudgetLimits::new(10.0, 0.7, 0.7, 5.0),
                "recon".into(),
                "priced/primary".into(),
                vec![],
                source.spend_reader(),
                source.pricing_verifier(),
            ))],
            ..Default::default()
        },
    )
    .expect("budget graph");
    let graph = Arc::new(graph);
    graph
        .invoke(json!({"messages":[{"role":"user","content":"continue"}]}))
        .await
        .expect("spend below cap permits model");
    assert_eq!(model_calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        settings.lock().await[0]["metadata"]["tags"],
        json!([
            "engagement:default-engagement",
            "agent:default-engagement:recon"
        ])
    );
    assert_eq!(proxy.inventory_calls.load(Ordering::SeqCst), 1);
    assert_eq!(proxy.spend_calls.load(Ordering::SeqCst), 2);
    server.abort();
}

#[tokio::test]
async fn capped_chat_openai_sends_budget_tags_at_top_level() {
    let temp = tempfile::tempdir().expect("key directory");
    let key_file = temp.path().join("proxy-key");
    std::fs::write(&key_file, "local-test-key").expect("key file");
    let (base, proxy, server) = mock_proxy(2.0, false).await;
    let source = ProxyBudgetClient::new(&base, key_file.clone()).expect("budget source");
    let model = Arc::new(
        ChatOpenAi::new(
            OpenAiConfig::new(&base, "priced/primary")
                .api_key_file(key_file)
                .streaming(Streaming::Never)
                .max_retries(0),
        )
        .expect("real Quantum ChatOpenAi"),
    );
    let graph = create_quantum_agent(
        model,
        AgentOpts {
            name: Some("recon".into()),
            middleware: vec![Arc::new(BudgetMiddleware::new(
                BudgetLimits::new(10.0, 0.0, 0.7, 5.0),
                "recon".into(),
                "priced/primary".into(),
                vec![],
                source.spend_reader(),
                source.pricing_verifier(),
            ))],
            ..Default::default()
        },
    )
    .expect("budget graph");
    let graph = Arc::new(graph);
    graph
        .invoke(json!({"messages":[{"role":"user","content":"continue"}]}))
        .await
        .expect("priced and below-cap model call");
    let requests = proxy.completions.lock().await;
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0]["metadata"]["tags"],
        json!([
            "engagement:default-engagement",
            "agent:default-engagement:recon"
        ])
    );
    assert!(requests[0].get("extra_body").is_none());
    server.abort();
}

#[tokio::test]
async fn spend_query_failure_keeps_python_fail_open_behavior() {
    let temp = tempfile::tempdir().expect("key directory");
    let key_file = temp.path().join("proxy-key");
    std::fs::write(&key_file, "local-test-key").expect("key file");
    let (base, proxy, server) = mock_proxy(0.0, true).await;
    let source = ProxyBudgetClient::new(&base, key_file).expect("budget source");
    let model_calls = Arc::new(AtomicUsize::new(0));
    let graph = create_quantum_agent(
        Arc::new(CountingModel {
            calls: model_calls.clone(),
            settings: Arc::new(Mutex::new(Vec::new())),
        }),
        AgentOpts {
            name: Some("recon".into()),
            middleware: vec![Arc::new(BudgetMiddleware::new(
                BudgetLimits::new(10.0, 0.0, 0.7, 5.0),
                "recon".into(),
                "priced/primary".into(),
                vec![],
                source.spend_reader(),
                source.pricing_verifier(),
            ))],
            ..Default::default()
        },
    )
    .expect("budget graph");
    let graph = Arc::new(graph);
    graph
        .invoke(json!({"messages":[{"role":"user","content":"continue"}]}))
        .await
        .expect("Python parity skips a failed spend read");
    assert_eq!(model_calls.load(Ordering::SeqCst), 1);
    assert_eq!(proxy.inventory_calls.load(Ordering::SeqCst), 1);
    assert_eq!(proxy.spend_calls.load(Ordering::SeqCst), 1);
    server.abort();
}

#[tokio::test]
async fn unpriced_fallback_is_rejected_by_live_inventory_before_spend() {
    let temp = tempfile::tempdir().expect("key directory");
    let key_file = temp.path().join("proxy-key");
    std::fs::write(&key_file, "local-test-key").expect("key file");
    let (base, proxy, server) = mock_proxy(0.0, false).await;
    let source = ProxyBudgetClient::new(&base, key_file).expect("budget source");
    let error =
        (source.pricing_verifier())(vec!["priced/primary".into(), "unpriced/fallback".into()])
            .await
            .expect_err("unpriced fallback");
    assert_eq!(
        error,
        PricingRejection::Untracked(vec!["unpriced/fallback".into()])
    );
    assert_eq!(proxy.inventory_calls.load(Ordering::SeqCst), 1);
    assert_eq!(proxy.spend_calls.load(Ordering::SeqCst), 0);
    server.abort();
}

#[test]
fn duplicate_route_requires_every_deployment_to_be_priced() {
    let rows = json!({"data":[
        {"model_name":"chat","model_info":{"input_cost_per_token":0.000001,"output_cost_per_token":0.000002}},
        {"model_name":"chat","model_info":{"input_cost_per_token":0.0,"output_cost_per_token":0.0}}
    ]});
    assert_eq!(parse_inventory(&rows).unwrap().get("chat"), Some(&false));
}
