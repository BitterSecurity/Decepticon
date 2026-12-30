use std::sync::Arc;
use std::time::Duration;

use decepticon_quantum_runtime::dc_v1;
use quantum_agent_harness::quantum_agent::constants::START;
use quantum_agent_harness::quantum_agent::graph::{CompileOpts, Graph, StateGraph, node_fn};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

async fn spawn() -> (String, tokio::task::JoinHandle<()>) {
    spawn_with(quantum_agent_api::GraphRegistry::new()).await
}

async fn spawn_runtime() -> (String, tokio::task::JoinHandle<()>) {
    let mut graphs = quantum_agent_api::GraphRegistry::new();
    graphs.register("decepticon", Arc::new(hold_graph()));
    spawn_with(graphs).await
}

async fn spawn_with(
    graphs: quantum_agent_api::GraphRegistry,
) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let upstream = format!("http://{address}");
    let router = quantum_agent_api::app(quantum_agent_api::ServerConfig::in_memory(graphs))
        .await
        .merge(dc_v1::routes(upstream.clone(), Default::default()));
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    (upstream, server)
}

fn hold_graph() -> Graph {
    let mut graph = StateGraph::messages_state();
    graph
        .add_node(
            "hold",
            node_fn(|_state, _ctx| async move {
                tokio::time::sleep(Duration::from_millis(1500)).await;
                Ok::<_, quantum_agent_harness::quantum_agent::errors::Fail>(Vec::<(
                    String,
                    quantum_agent_harness::quantum_agent::checkpoint::value::CVal,
                )>::new(
                ))
            }),
        )
        .unwrap();
    graph.add_edge(START, "hold").unwrap();
    graph.compile(CompileOpts::default()).unwrap()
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
    let operations = contract["operations"].as_array().unwrap();
    for name in [
        "list",
        "prepare",
        "start",
        "attach",
        "observe_transcript",
        "observe_live",
        "message",
        "cancel",
    ] {
        assert!(operations.iter().any(|item| item == name), "{name}");
    }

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

#[tokio::test(flavor = "multi_thread")]
async fn dc_v1_prepares_starts_messages_streams_and_cancels() {
    let (base, server) = spawn_runtime().await;
    let client = reqwest::Client::new();
    let prepared: Value = client
        .post(format!("{base}/dc/v1/engagements"))
        .json(&json!({
            "engagement": "local-review",
            "workspace": "/private/workspace",
            "role": "decepticon",
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let session = prepared["session"].as_str().unwrap().to_owned();
    assert_eq!(prepared["engagement"], "local-review");
    assert_eq!(prepared["role"], "decepticon");

    let runs: Value = client
        .get(format!("{base}/threads/{session}/runs"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(runs, json!([]));

    let started: Value = client
        .post(format!(
            "{base}/dc/v1/sessions/{session}/attempts?engagement=local-review&workspace=/private/workspace"
        ))
        .json(&json!({}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let attempt = started["attempt"].as_str().unwrap().to_owned();
    assert_eq!(started["session"], session);

    let live = client
        .get(format!(
            "{base}/dc/v1/sessions/{session}/attempts/{attempt}/stream?engagement=local-review&workspace=/private/workspace"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(live.status(), reqwest::StatusCode::OK);
    assert!(
        live.headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .contains("text/event-stream")
    );
    let first = live.text().await.unwrap();
    let cursor = first
        .lines()
        .find_map(|line| line.strip_prefix("id: "))
        .map(str::trim)
        .unwrap_or("")
        .to_owned();

    let resumed = client
        .get(format!(
            "{base}/dc/v1/sessions/{session}/attempts/{attempt}/stream?engagement=local-review&workspace=/private/workspace"
        ))
        .header("Last-Event-ID", &cursor)
        .send()
        .await
        .unwrap();
    assert_eq!(resumed.status(), reqwest::StatusCode::OK);
    let replay = resumed.text().await.unwrap();
    if !cursor.is_empty() {
        assert!(!replay.contains(&format!("id: {cursor}")));
    }

    let messaged = client
        .post(format!(
            "{base}/dc/v1/sessions/{session}/messages?engagement=local-review&workspace=/private/workspace"
        ))
        .json(&json!({ "message": "keep the current scope" }))
        .send()
        .await
        .unwrap();
    assert!(messaged.status().is_success(), "{messaged:?}");

    let queued: Value = client
        .post(format!(
            "{base}/dc/v1/sessions/{session}/messages?engagement=local-review&workspace=/private/workspace"
        ))
        .json(&json!({ "message": "second turn" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(queued["session"], session);
    let queued_again: Value = client
        .post(format!(
            "{base}/dc/v1/sessions/{session}/messages?engagement=local-review&workspace=/private/workspace"
        ))
        .json(&json!({ "message": "third turn" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(queued_again["session"], session);

    let cancelled: Value = client
        .post(format!(
            "{base}/dc/v1/sessions/{session}/cancel?engagement=local-review&workspace=/private/workspace"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cancelled["session"], session);
    assert_eq!(cancelled["cancelled"], true);
    let after_cancel: Value = client
        .get(format!("{base}/threads/{session}/runs"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        after_cancel
            .as_array()
            .unwrap()
            .iter()
            .all(|run| run["status"] != "running" && run["status"] != "pending")
    );

    let modeled = client
        .post(format!(
            "{base}/dc/v1/sessions/{session}/messages?engagement=local-review&workspace=/private/workspace"
        ))
        .json(&json!({ "message": "/model openai/gpt-5.5 keep going" }))
        .send()
        .await
        .unwrap();
    assert!(modeled.status().is_success(), "{modeled:?}");
    let modeled_body: Value = modeled.json().await.unwrap();
    let modeled_run: Value = client
        .get(format!(
            "{base}/threads/{session}/runs/{}",
            modeled_body["attempt"].as_str().unwrap()
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        modeled_run["kwargs"]["config"]["configurable"]["model_override"],
        "openai/gpt-5.5"
    );
    assert_eq!(
        modeled_run["kwargs"]["input"]["messages"][0]["content"],
        "keep going"
    );

    let idle: Value = client
        .post(format!(
            "{base}/dc/v1/sessions/{session}/cancel?engagement=local-review&workspace=/private/workspace"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    if idle["cancelled"] == false {
        assert!(idle["attempt"].is_null());
    }

    let assistants: Value = client
        .post(format!("{base}/assistants/search"))
        .json(&json!({ "graph_id": "decepticon" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(assistants[0]["graph_id"], "decepticon");

    server.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn dc_v1_live_stream_preserves_upstream_interruption_after_delivered_event() {
    const SESSION: &str = "00000000-0000-4000-8000-000000000081";
    const ATTEMPT: &str = "00000000-0000-4000-8000-000000000082";
    const EVENT: &[u8] = b"id: cursor-1\nevent: values\ndata: {\"synthetic\":true}\n\n";
    let upstream = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_url = format!("http://{}", upstream.local_addr().unwrap());
    let (interrupt, interrupted) = tokio::sync::oneshot::channel();
    let upstream_task = tokio::spawn(async move {
        let paths = [
            format!("/threads/{SESSION}"),
            format!("/threads/{SESSION}/runs/{ATTEMPT}"),
            format!("/threads/{SESSION}/runs/{ATTEMPT}/stream?cancel_on_disconnect=0"),
        ];
        for (index, path) in paths.iter().enumerate() {
            let (mut socket, _) = upstream.accept().await.unwrap();
            let mut request = Vec::new();
            let mut buffer = [0_u8; 1024];
            while !request.windows(4).any(|bytes| bytes == b"\r\n\r\n") {
                let count = socket.read(&mut buffer).await.unwrap();
                assert_ne!(count, 0);
                request.extend_from_slice(&buffer[..count]);
            }
            assert_eq!(
                String::from_utf8_lossy(&request).lines().next().unwrap(),
                format!("GET {path} HTTP/1.1")
            );
            if index == 2 {
                socket.write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        EVENT.len() + 1,
                    ).as_bytes()
                ).await.unwrap();
                socket.write_all(EVENT).await.unwrap();
                socket.flush().await.unwrap();
                interrupted.await.unwrap();
                socket.shutdown().await.unwrap();
                return;
            }
            let body = if index == 0 {
                json!({
                    "thread_id": SESSION,
                    "metadata": {
                        "engagement_name": "local-review",
                        "workspace_path": "/private/workspace",
                    },
                })
            } else {
                json!({"run_id": ATTEMPT, "thread_id": SESSION})
            }
            .to_string();
            socket.write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(), body
                ).as_bytes()
            ).await.unwrap();
            socket.shutdown().await.unwrap();
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let adapter_url = format!("http://{}", listener.local_addr().unwrap());
    let adapter = tokio::spawn(async move {
        axum::serve(listener, dc_v1::routes(upstream_url, Default::default()))
            .await
            .unwrap();
    });
    let mut response = reqwest::Client::new()
        .get(format!(
            "{adapter_url}/dc/v1/sessions/{SESSION}/attempts/{ATTEMPT}/stream?engagement=local-review&workspace=/private/workspace"
        ))
        .timeout(Duration::from_secs(5))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let mut delivered = Vec::new();
    while delivered.len() < EVENT.len() {
        delivered.extend_from_slice(&response.chunk().await.unwrap().unwrap());
    }
    assert_eq!(delivered, EVENT);
    interrupt.send(()).unwrap();
    let terminal = response.chunk().await;
    assert!(
        terminal.is_err(),
        "interrupted stream ended successfully: {terminal:?}"
    );
    upstream_task.await.unwrap();
    adapter.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn dc_v1_operations_fail_closed_on_scope_and_binding() {
    let (base, server) = spawn_runtime().await;
    let client = reqwest::Client::new();
    let missing_role = client
        .post(format!("{base}/dc/v1/engagements"))
        .json(&json!({
            "engagement": "local-review",
            "workspace": "/private/workspace",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(missing_role.status(), reqwest::StatusCode::BAD_REQUEST);

    let prepared: Value = client
        .post(format!("{base}/dc/v1/engagements"))
        .json(&json!({
            "engagement": "local-review",
            "workspace": "/private/workspace",
            "role": "decepticon",
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let session = prepared["session"].as_str().unwrap();

    let missing_scope = client
        .post(format!("{base}/dc/v1/sessions/{session}/attempts"))
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(missing_scope.status(), reqwest::StatusCode::BAD_REQUEST);

    let foreign = client
        .post(format!(
            "{base}/dc/v1/sessions/{session}/attempts?engagement=foreign&workspace=/private/workspace"
        ))
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(foreign.status(), reqwest::StatusCode::NOT_FOUND);

    let unbound = "2e4e8c1f-e9c0-4f5a-852f-ae4b2c2abb1f";
    create_thread(&base, unbound, json!({ "assistantId": "decepticon" })).await;
    let unbound_start = client
        .post(format!(
            "{base}/dc/v1/sessions/{unbound}/attempts?engagement=local-review&workspace=/private/workspace"
        ))
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(unbound_start.status(), reqwest::StatusCode::CONFLICT);

    let missing_message = client
        .post(format!(
            "{base}/dc/v1/sessions/{session}/messages?engagement=local-review&workspace=/private/workspace"
        ))
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(missing_message.status(), reqwest::StatusCode::BAD_REQUEST);

    let missing_attempt = client
        .get(format!(
            "{base}/dc/v1/sessions/{session}/attempts/11111111-1111-4111-8111-111111111111/stream?engagement=local-review&workspace=/private/workspace"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(missing_attempt.status(), reqwest::StatusCode::NOT_FOUND);

    let foreign_reuse = client
        .post(format!("{base}/dc/v1/engagements"))
        .json(&json!({
            "engagement": "foreign",
            "workspace": "/other/workspace",
            "role": "decepticon",
            "session": session,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(foreign_reuse.status(), reqwest::StatusCode::NOT_FOUND);

    let role_reuse = client
        .post(format!("{base}/dc/v1/engagements"))
        .json(&json!({
            "engagement": "local-review",
            "workspace": "/private/workspace",
            "role": "soundwave",
            "session": session,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(role_reuse.status(), reqwest::StatusCode::CONFLICT);

    let role_start = client
        .post(format!(
            "{base}/dc/v1/sessions/{session}/attempts?engagement=local-review&workspace=/private/workspace"
        ))
        .json(&json!({ "role": "soundwave" }))
        .send()
        .await
        .unwrap();
    assert_eq!(role_start.status(), reqwest::StatusCode::CONFLICT);

    let named = client
        .post(format!("{base}/dc/v1/engagements"))
        .json(&json!({
            "engagement": "local-review",
            "workspace": "/private/workspace",
            "role": "decepticon",
            "session": "named-session",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(named.status(), reqwest::StatusCode::BAD_REQUEST);

    server.abort();
}
