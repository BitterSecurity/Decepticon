use decepticon_quantum_runtime::dc_v1;
use serde_json::{Value, json};

async fn spawn() -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let upstream = format!("http://{address}");
    let router = quantum_agent_api::app(quantum_agent_api::ServerConfig::in_memory(
        quantum_agent_api::GraphRegistry::new(),
    ))
    .await
    .merge(dc_v1::routes(upstream.clone()));
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    (upstream, server)
}

async fn create_thread(base: &str, id: &str, metadata: Value) {
    let response = reqwest::Client::new()
        .post(format!("{base}/threads"))
        .json(&json!({ "thread_id": id, "metadata": metadata }))
        .send()
        .await
        .unwrap();
    assert!(response.status().is_success(), "{response:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn dc_v1_lists_attaches_and_observes_bound_sessions() {
    let (base, server) = spawn().await;
    let session = "c7d9c82f-8e31-447f-834e-f014bb13f0c0";
    create_thread(
        &base,
        session,
        json!({
            "engagement_name": "local-review",
            "workspace_path": "/private/workspace",
            "assistantId": "decepticon",
        }),
    )
    .await;
    create_thread(
        &base,
        "ac8d3ad7-02f4-4df2-ae77-e8f113ab01a0",
        json!({
            "engagement_name": "foreign",
            "workspace_path": "/other/workspace",
            "assistantId": "soundwave",
        }),
    )
    .await;
    let client = reqwest::Client::new();
    let contract: Value = client
        .get(format!("{base}/dc/v1"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(contract["contract"], "dc/v1");
    assert_eq!(contract["default_path"], false);

    let listed: Value = client
        .get(format!("{base}/dc/v1/engagements"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let names = listed["engagements"].as_array().unwrap();
    assert!(names.iter().any(|name| name == "local-review"));
    assert!(names.iter().any(|name| name == "foreign"));

    let sessions: Value = client
        .get(format!(
            "{base}/dc/v1/engagements/local-review/sessions?workspace=/private/workspace"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(sessions["sessions"][0]["session"], session);

    let attached: Value = client
        .get(format!(
            "{base}/dc/v1/sessions/{session}?engagement=local-review&workspace=/private/workspace"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(attached["role"], "decepticon");

    let events: Value = client
        .get(format!(
            "{base}/dc/v1/sessions/{session}/events?engagement=local-review&workspace=/private/workspace&after_index=1&limit=1"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(events["after_index"], 1);
    assert_eq!(events["next_index"], 1);
    assert_eq!(events["events"], json!([]));

    let foreign = client
        .get(format!(
            "{base}/dc/v1/sessions/{session}?engagement=foreign&workspace=/private/workspace"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(foreign.status(), reqwest::StatusCode::NOT_FOUND);

    let missing_scope = client
        .get(format!("{base}/dc/v1/sessions/{session}"))
        .send()
        .await
        .unwrap();
    assert_eq!(missing_scope.status(), reqwest::StatusCode::BAD_REQUEST);

    server.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn dc_v1_rejects_unbound_and_missing_sessions() {
    let (base, server) = spawn().await;
    let unbound = "2e4e8c1f-e9c0-4f5a-852f-ae4b2c2abb1f";
    create_thread(&base, unbound, json!({ "assistantId": "decepticon" })).await;
    let client = reqwest::Client::new();
    let unbound_attach = client
        .get(format!(
            "{base}/dc/v1/sessions/{unbound}?engagement=local-review&workspace=/private/workspace"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(unbound_attach.status(), reqwest::StatusCode::CONFLICT);

    let missing = client
        .get(format!(
            "{base}/dc/v1/sessions/11111111-1111-4111-8111-111111111111?engagement=local-review&workspace=/private/workspace"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), reqwest::StatusCode::NOT_FOUND);
    server.abort();
}
