use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use axum::{Router, routing::get};
use decepticon_quantum_runtime::dc_v1;
use quantum_agent_api::{App, AppState, GraphRegistry, ServerConfig};
use quantum_agent_checkpoint::base::{CheckpointConfig, Saver, empty_checkpoint};
use quantum_agent_checkpoint::memory::MemorySaver;
use quantum_agent_checkpoint::serde::encrypted::{AesEax, Cipher};
use quantum_agent_checkpoint::serde::{Serde, Typed};
use quantum_agent_checkpoint::value::CVal;
use quantum_agent_harness::quantum_agent::errors::Fail;
use quantum_agent_harness::quantum_agent_llm::chat_model::{ChatModel, ModelRequest};
use quantum_agent_harness::{QuantumAgentOpts, create_quantum_agent_preset};
use serde_json::{Value, json};

const SESSION: &str = "286e519a-a464-4772-9b22-f92716123e91";
const SCOPE: &str = "engagement=fixture&workspace=/synthetic/workspace";
static VERSION: AtomicU64 = AtomicU64::new(1);
const MAX_PAGE_BYTES: usize = 1_048_576;

struct NoProvider;
impl ChatModel for NoProvider {
    fn invoke(
        &self,
        _request: ModelRequest,
    ) -> quantum_agent_checkpoint::value::BoxFut<Result<Value, Fail>> {
        Box::pin(async { panic!("observation and state updates must not invoke a model") })
    }
}

struct Listener {
    base: String,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Listener {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn listen(router: Router, listener: tokio::net::TcpListener) -> Listener {
    let base = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    Listener { base, task }
}

async fn serve_source(app: App) -> Listener {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let router =
        quantum_agent_api::api::router(app, None).merge(dc_v1::routes(base, Default::default()));
    listen(router, listener).await
}

async fn source(cipher: Option<Arc<dyn Cipher>>) -> App {
    let mut graphs = GraphRegistry::new();
    // The shipped preset uses delta_messages=true, including its real serializer,
    // snapshot cadence, filesystem state and message reducers. No model may run.
    let graph =
        create_quantum_agent_preset(Arc::new(NoProvider), QuantumAgentOpts::default()).unwrap();
    graphs.register("fixture", Arc::new(graph));
    let mut app = AppState::new(ServerConfig::in_memory(graphs)).await;
    let saver = match cipher {
        Some(cipher) => MemorySaver::default().with_cipher(cipher),
        None => MemorySaver::default(),
    };
    Arc::get_mut(&mut app).unwrap().saver = Saver::new(saver);
    app
}

async fn bound(app: &App, session: &str) {
    let mut thread = quantum_agent_api::model::Thread::new(
        session.to_owned(),
        json!({
            "engagement_name": "fixture", "workspace_path": "/synthetic/workspace",
            "assistantId": "decepticon", "graph_id": "fixture",
        })
        .as_object()
        .unwrap()
        .clone(),
    );
    // Deliberately stale, large cached state: neither binding nor transcript may read it.
    thread.values =
        Some(json!({"messages": [{"content": "STALE"}], "files": "x".repeat(1_100_000)}));
    app.meta.thread_put(thread).await.unwrap();
}

async fn seed(app: &App, session: &str, messages: Typed, files: Option<Typed>) {
    let mut checkpoint = empty_checkpoint();
    let revision = VERSION.fetch_add(1, Ordering::Relaxed);
    checkpoint
        .channel_values
        .insert("messages".into(), messages);
    checkpoint
        .channel_versions
        .insert("messages".into(), json!(revision));
    if let Some(files) = files {
        checkpoint.channel_values.insert("files".into(), files);
        checkpoint
            .channel_versions
            .insert("files".into(), json!(revision));
    }
    let versions = checkpoint.channel_versions.clone();
    app.saver
        .put_checkpoint(
            &CheckpointConfig::new(session, "", None),
            checkpoint,
            &json!({}),
            &versions,
        )
        .await
        .unwrap();
}

fn encoded(messages: Value) -> Typed {
    Typed::channel("messages", &CVal::json(messages))
}

async fn page(client: &reqwest::Client, server: &Listener, after: u64, limit: usize) -> Value {
    let response = client
        .get(format!(
            "{}/dc/v1/sessions/{SESSION}/events?{SCOPE}&after_index={after}&limit={limit}",
            server.base
        ))
        .send()
        .await
        .unwrap();
    assert!(response.status().is_success(), "{}", response.status());
    let bytes = response.bytes().await.unwrap();
    assert!(bytes.len() <= MAX_PAGE_BYTES);
    serde_json::from_slice(&bytes).unwrap()
}

async fn verify_delta_history(app: &App, server: &Listener) {
    let client = reqwest::Client::new();
    let updates = [
        json!({"messages":{"__overwrite__":[
            {"id":"a","type":"human","content":"a".repeat(600_000)},
            {"id":"b","type":"ai","content":"b".repeat(600_000)}
        ]}, "files": {"/synthetic/large": {
            "content":["f".repeat(1_100_000)],
            "created_at":"2026-12-26T00:00:00Z", "modified_at":"2026-12-26T00:00:00Z"
        }}}),
        json!({"messages":[{"id":"a","type":"human","content":"edited a"}]}),
        json!({"messages":[{"id":"b","type":"remove","content":""}]}),
        json!({"messages":[{"id":"c","type":"ai","content":"new c"}]}),
        json!({"messages":[
            {"id":"__remove_all__","type":"remove","content":""},
            {"id":"d","type":"human","content":"reset d"}
        ]}),
        json!({"messages":{"__overwrite__":[{"id":"e","type":"human","content":"overwritten e"}]}}),
    ];
    let mut saw_delta = false;
    for (step, values) in updates.into_iter().enumerate() {
        let response = client
            .post(format!("{}/threads/{SESSION}/state", server.base))
            .json(&json!({"values":values,"as_node":"model"}))
            .send()
            .await
            .unwrap();
        assert!(
            response.status().is_success(),
            "update status {}",
            response.status()
        );
        let latest = app
            .saver
            .messages_view(Vec::new())
            .get_tuple(&CheckpointConfig::new(SESSION, "", None))
            .await
            .unwrap()
            .unwrap();
        saw_delta |= latest.checkpoint.channel_versions.contains_key("messages")
            && !latest.checkpoint.channel_values.contains_key("messages");
        let full_state = client
            .get(format!("{}/threads/{SESSION}/state", server.base))
            .send()
            .await
            .unwrap();
        assert!(full_state.status().is_success());
        let bytes = full_state.bytes().await.unwrap();
        assert!(
            bytes.len() > MAX_PAGE_BYTES,
            "large files must remain in authoritative state"
        );
        let state: Value = serde_json::from_slice(&bytes).unwrap();
        let expected = state["values"]["messages"].as_array().unwrap();
        let mut cursor = 0;
        for (index, message) in expected.iter().enumerate() {
            let result = page(&client, server, cursor, 1).await;
            assert_eq!(
                result["events"],
                json!([{
                    "index":index, "type":message["type"], "content":message["content"],
                    "tool_calls":message.get("tool_calls").cloned().unwrap_or(json!([]))
                }]),
                "authoritative delta state mismatch at step {step}"
            );
            cursor = result["next_index"].as_u64().unwrap();
        }
        assert_eq!(page(&client, server, cursor, 1).await["events"], json!([]));
        let contents: Vec<&str> = expected
            .iter()
            .map(|message| message["content"].as_str().unwrap())
            .collect();
        match step {
            1 => assert!(contents[0] == "edited a" && contents.len() == 2),
            2 => assert_eq!(contents, ["edited a"]),
            3 => assert_eq!(contents, ["edited a", "new c"]),
            4 => assert_eq!(contents, ["reset d"]),
            5 => assert_eq!(contents, ["overwritten e"]),
            _ => {}
        }
    }
    assert!(
        saw_delta,
        "fixture must exercise real unsnapshotted delta checkpoints"
    );
    verify_live_pending_messages(app, server).await;
}

async fn verify_live_pending_messages(app: &App, server: &Listener) {
    use quantum_agent_harness::quantum_agent::constants::{INPUT, START};
    let client = reqwest::Client::new();
    // Prepare the real START task without executing any node or model.
    let response = client
        .post(format!("{}/threads/{SESSION}/state", server.base))
        .json(&json!({"as_node":INPUT,"values":{"messages":[
            {"id":"queued-input","type":"human","content":"queued input"}
        ]}}))
        .send()
        .await
        .unwrap();
    assert!(response.status().is_success());
    let graph = &app.graphs.get("fixture").unwrap().graph;
    let snapshot = quantum_agent_harness::quantum_agent::pregel::get_state(
        graph, &app.saver, SESSION, None, false,
    )
    .await
    .unwrap();
    let task = snapshot
        .tasks
        .iter()
        .find(|task| task.name == START)
        .expect("real pending START task");
    let checkpoint = snapshot.checkpoint_id.as_deref().unwrap();
    // Synthetic completed-task writes at the actual authoritative saver boundary.
    // The unrelated pending files write must not enter the transcript projection.
    app.saver
        .put_writes(
            SESSION,
            "",
            checkpoint,
            &task.id,
            &[
                (
                    "messages".into(),
                    CVal::json(json!([
                        {"id":"pending-completed","type":"human","content":"finished pending task"}
                    ])),
                ),
                (
                    "files".into(),
                    CVal::json(json!({"/synthetic/pending-large":{
                        "content":["p".repeat(1_100_000)],
                        "created_at":"2026-12-26T00:00:00Z", "modified_at":"2026-12-26T00:00:00Z"
                    }})),
                ),
            ],
            "",
        )
        .await
        .unwrap();
    let response = client
        .get(format!("{}/threads/{SESSION}/state", server.base))
        .send()
        .await
        .unwrap();
    assert!(response.status().is_success());
    let bytes = response.bytes().await.unwrap();
    assert!(bytes.len() > MAX_PAGE_BYTES);
    let authoritative: Value = serde_json::from_slice(&bytes).unwrap();
    let expected = authoritative["values"]["messages"].as_array().unwrap();
    assert!(
        expected
            .iter()
            .any(|message| message["content"] == "finished pending task")
    );
    for (index, message) in expected.iter().enumerate() {
        let actual = page(&client, server, index as u64, 1).await;
        assert_eq!(
            actual["events"],
            json!([{
                "index":index,"type":message["type"],"content":message["content"],
                "tool_calls":message.get("tool_calls").cloned().unwrap_or(json!([]))
            }])
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn dc_v1_transcript_shipped_delta_graph_matches_authoritative_state() {
    let app = source(None).await;
    bound(&app, SESSION).await;
    let server = serve_source(app.clone()).await;
    verify_delta_history(&app, &server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn dc_v1_transcript_pages_real_large_checkpoint() {
    let app = source(None).await;
    bound(&app, SESSION).await;
    let messages: Vec<Value> = (0..6)
        .map(|index| {
            json!({
                "type": if index == 0 { "human" } else { "ai" },
                "content": format!("{index}:{}", "m".repeat(600_000)),
                "tool_calls": [],
            })
        })
        .collect();
    let encoded_messages = encoded(json!(messages));
    let files = Typed::msgpack(&json!({"/synthetic/file": "f".repeat(1_100_000)}));
    assert!(files.data.len() > 1_048_576);
    assert!(encoded_messages.data.len() > 1_048_576);
    seed(&app, SESSION, encoded_messages, Some(files)).await;
    let server = serve_source(app.clone()).await;
    let client = reqwest::Client::new();
    for (index, expected) in messages.iter().enumerate() {
        let result = page(&client, &server, index as u64, 1).await;
        assert_eq!(result["session"], SESSION);
        assert_eq!(result["after_index"], index);
        assert_eq!(result["next_index"], index + 1);
        assert_eq!(
            result["events"],
            json!([{
                "index": index, "type": expected["type"], "content": expected["content"], "tool_calls": [],
            }])
        );
    }
    let byte_full = page(&client, &server, 0, 100).await;
    assert_eq!(byte_full["next_index"], 1);
    assert_eq!(
        page(&client, &server, 1, 100).await["events"][0]["index"],
        1
    );
    for after in [6, 99, u64::MAX] {
        let result = page(&client, &server, after, 1).await;
        assert_eq!(result["events"], json!([]));
        assert_eq!(result["next_index"], after);
    }
    // A later committed checkpoint is authoritative, not an append-only side cache.
    seed(&app, SESSION, encoded(json!([{"type": "tool", "content": "replacement", "tool_calls": [{"name": "synthetic"}]}])), None).await;
    let changed = page(&client, &server, 0, 1).await;
    assert_eq!(changed["events"][0]["content"], "replacement");
    assert_eq!(changed["events"][0]["type"], "tool");
    assert_eq!(page(&client, &server, 1, 1).await["events"], json!([]));
}

#[tokio::test(flavor = "multi_thread")]
async fn dc_v1_transcript_unavailable_graph_does_not_hide_persisted_history() {
    let app = source(None).await;
    bound(&app, SESSION).await;
    app.meta
        .thread_modify(SESSION, &mut |thread| {
            thread.metadata.remove("graph_id");
            thread
                .metadata
                .insert("assistantId".into(), json!("fixture"));
        })
        .await
        .unwrap();
    let server = serve_source(app.clone()).await;
    let client = reqwest::Client::new();
    // Missing graph information is ordinary for a new thread only when the
    // authoritative saver confirms there is no checkpoint, despite cached data.
    assert_eq!(page(&client, &server, 0, 1).await["events"], json!([]));
    seed(
        &app,
        SESSION,
        encoded(json!([{"type":"human","content":"persisted"}])),
        Some(Typed::msgpack(&json!({"file":"f".repeat(1_100_000)}))),
    )
    .await;
    for graph_id in [None, Some("unavailable-graph")] {
        app.meta
            .thread_modify(SESSION, &mut |thread| {
                if let Some(graph_id) = graph_id {
                    thread.metadata.insert("graph_id".into(), json!(graph_id));
                } else {
                    thread.metadata.remove("graph_id");
                }
            })
            .await
            .unwrap();
        let direct = client
            .get(format!(
                "{}/threads/{SESSION}/transcript?{SCOPE}",
                server.base,
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(direct.status(), reqwest::StatusCode::SERVICE_UNAVAILABLE);
        assert!(
            direct.json::<Value>().await.unwrap()["detail"]
                .as_str()
                .unwrap()
                .contains("graph")
        );
        let observed = client
            .get(format!(
                "{}/dc/v1/sessions/{SESSION}/events?{SCOPE}",
                server.base,
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(observed.status(), reqwest::StatusCode::BAD_GATEWAY);
    }
    app.meta
        .thread_modify(SESSION, &mut |thread| {
            thread.metadata.insert("graph_id".into(), json!("fixture"));
        })
        .await
        .unwrap();
    assert_eq!(
        page(&client, &server, 0, 1).await["events"][0]["content"],
        "persisted"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn dc_v1_transcript_count_limits_preserve_cursor_continuation() {
    let app = source(None).await;
    bound(&app, SESSION).await;
    let messages: Vec<Value> = (0..105)
        .map(|index| {
            json!({
                "type":"human", "content":format!("message {index}"),
            })
        })
        .collect();
    seed(&app, SESSION, encoded(json!(messages)), None).await;
    let server = serve_source(app).await;
    let client = reqwest::Client::new();
    for limit in [100, 101, usize::MAX] {
        let first = page(&client, &server, 0, limit).await;
        assert_eq!(first["events"].as_array().unwrap().len(), 100);
        assert_eq!(first["next_index"], 100);
        let cursor = first["next_index"].as_u64().unwrap();
        let last = page(&client, &server, cursor, limit).await;
        assert_eq!(last["events"][0]["index"], 100);
        assert_eq!(last["events"].as_array().unwrap().len(), 5);
        assert_eq!(last["next_index"], 105);
        assert_eq!(
            page(&client, &server, 105, limit).await["events"],
            json!([])
        );
    }
    // The authoritative API and adapter both clamp to the same 100-event cap.
    let direct: Value = client
        .get(format!(
            "{}/threads/{SESSION}/transcript?{SCOPE}&limit=101",
            server.base,
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(direct["events"].as_array().unwrap().len(), 100);
    assert_eq!(direct["next_index"], 100);
    assert_eq!(page(&client, &server, 0, 0).await["next_index"], 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn dc_v1_transcript_empty_bad_cursors_and_scope_before_checkpoint() {
    let app = source(None).await;
    bound(&app, SESSION).await;
    let server = serve_source(app.clone()).await;
    let client = reqwest::Client::new();
    assert_eq!(page(&client, &server, 0, 1).await["events"], json!([]));
    // This checkpoint has invalid messages state: denials must precede access.
    seed(
        &app,
        SESSION,
        Typed::msgpack(&"invalid messages state"),
        None,
    )
    .await;
    for (suffix, expected) in [
        ("engagement=foreign&workspace=/synthetic/workspace", 404),
        ("engagement=fixture&workspace=/foreign", 404),
        ("engagement=fixture", 400),
        ("workspace=/synthetic/workspace", 400),
        ("engagement=&workspace=/synthetic/workspace", 400),
    ] {
        let response = client
            .get(format!(
                "{}/dc/v1/sessions/{SESSION}/events?{suffix}",
                server.base
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), expected);
        let response = client
            .get(format!(
                "{}/threads/{SESSION}/transcript?{suffix}",
                server.base
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), expected);
    }
    for cursor in ["-1", "nope", "18446744073709551616", "1&after_index=2"] {
        let response = client
            .get(format!(
                "{}/dc/v1/sessions/{SESSION}/events?{SCOPE}&after_index={cursor}",
                server.base
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::BAD_REQUEST);
    }
    for limit in ["-1", "nope", "18446744073709551616"] {
        let response = client
            .get(format!(
                "{}/dc/v1/sessions/{SESSION}/events?{SCOPE}&limit={limit}",
                server.base
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::BAD_REQUEST);
    }
    let response = client
        .get(format!(
            "{}/dc/v1/sessions/not-a-uuid/events?{SCOPE}",
            server.base
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::BAD_REQUEST);
    let response = client
        .get(format!(
            "{}/dc/v1/sessions/00000000-0000-4000-8000-000000000000/events?{SCOPE}",
            server.base
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::NOT_FOUND);
    let response = client
        .get(format!(
            "{}/dc/v1/sessions/{SESSION}/events?{SCOPE}",
            server.base
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::BAD_GATEWAY);
    app.meta
        .thread_modify(SESSION, &mut |thread| {
            thread.metadata.remove("workspace_path");
        })
        .await
        .unwrap();
    let response = client
        .get(format!(
            "{}/dc/v1/sessions/{SESSION}/events?{SCOPE}",
            server.base
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::CONFLICT);
}

#[tokio::test(flavor = "multi_thread")]
async fn dc_v1_transcript_malformed_state_and_oversized_event() {
    let app = source(None).await;
    bound(&app, SESSION).await;
    let server = serve_source(app.clone()).await;
    let client = reqwest::Client::new();
    for malformed in [
        json!("not a message list"),
        json!(123),
        json!({"unexpected": "object"}),
    ] {
        seed(&app, SESSION, Typed::msgpack(&malformed), None).await;
        let response = client
            .get(format!(
                "{}/dc/v1/sessions/{SESSION}/events?{SCOPE}",
                server.base
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::BAD_GATEWAY);
    }
    seed(
        &app,
        SESSION,
        encoded(json!([
            {"content": "x".repeat(1_100_000)}, {"content": "after oversized"},
        ])),
        None,
    )
    .await;
    let response = client
        .get(format!(
            "{}/dc/v1/sessions/{SESSION}/events?{SCOPE}&limit=1",
            server.base
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::PAYLOAD_TOO_LARGE);
    assert!(
        response.json::<Value>().await.unwrap()["detail"]
            .as_str()
            .unwrap()
            .contains("event")
    );
    assert_eq!(
        page(&client, &server, 1, 1).await["events"][0]["content"],
        "after oversized"
    );
    // JSON escaping, not just msgpack byte length, determines output bounds.
    seed(
        &app,
        SESSION,
        encoded(json!([{"content": "\0".repeat(200_000)}])),
        None,
    )
    .await;
    let response = client
        .get(format!(
            "{}/dc/v1/sessions/{SESSION}/events?{SCOPE}",
            server.base
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test(flavor = "multi_thread")]
async fn dc_v1_transcript_legacy_encrypted_channel_still_reads() {
    let cipher: Arc<dyn Cipher> = Arc::new(AesEax::new(&[17u8; 32]).unwrap());
    let app = source(Some(cipher.clone())).await;
    bound(&app, SESSION).await;
    let server = serve_source(app.clone()).await;
    verify_delta_history(&app, &server).await;
    let serializer = Serde {
        cipher: Some(cipher),
    };
    let messages = serializer.seal(encoded(json!([
        {"type": "human", "content": "first".repeat(120_000)},
        {"type": "ai", "content": "second".repeat(100_000)},
    ])));
    assert!(messages.data.len() > 1_048_576);
    // Invalid unrelated encrypted state must not even be opened by transcript reads.
    seed(
        &app,
        SESSION,
        messages,
        Some(Typed::new("msgpack+aes", vec![0; 1_100_000])),
    )
    .await;
    let client = reqwest::Client::new();
    assert_eq!(
        page(&client, &server, 0, 1).await["events"][0]["type"],
        "human"
    );
    assert_eq!(
        page(&client, &server, 1, 1).await["events"][0]["type"],
        "ai"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn dc_v1_transcript_custom_saver_explicitly_requires_projection() {
    let mut app = source(None).await;
    Arc::get_mut(&mut app).unwrap().saver = Saver::from_base(Arc::new(
        quantum_agent_checkpoint::base::ExampleSaver::default(),
    ));
    bound(&app, SESSION).await;
    let server = serve_source(app).await;
    let response = reqwest::Client::new()
        .get(format!(
            "{}/dc/v1/sessions/{SESSION}/events?{SCOPE}",
            server.base,
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::BAD_GATEWAY);
    assert!(
        response.json::<Value>().await.unwrap()["detail"]
            .as_str()
            .unwrap()
            .contains("does not support")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn dc_v1_transcript_rejects_malformed_upstream_pages_and_failures() {
    let replies = Arc::new(Mutex::new((200u16, String::new())));
    let response_state = replies.clone();
    let upstream = Router::new().route(
        "/threads/{id}/transcript",
        get(move || {
            let response_state = response_state.clone();
            async move {
                let (status, body) = response_state.lock().unwrap().clone();
                (axum::http::StatusCode::from_u16(status).unwrap(), body)
            }
        }),
    );
    let upstream = listen(
        upstream,
        tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap(),
    )
    .await;
    let adapter = listen(
        dc_v1::routes(upstream.base.clone(), Default::default()),
        tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap(),
    )
    .await;
    let client = reqwest::Client::new();
    let event = json!({"index":0,"type":"ai","content":"text","tool_calls":[]});
    for invalid in [
        json!({}),
        json!({"session":"foreign","after_index":0,"next_index":1,"events":[event.clone()]}),
        json!({"session":SESSION,"after_index":0,"next_index":0,"events":[event.clone()]}),
        json!({"session":SESSION,"after_index":0,"next_index":1,"events":[{"index":9,"type":"ai","content":"text","tool_calls":[]}]}),
        json!({"session":SESSION,"after_index":0,"next_index":2,"events":[event.clone(),event]}),
    ] {
        *replies.lock().unwrap() = (200, invalid.to_string());
        let response = client
            .get(format!(
                "{}/dc/v1/sessions/{SESSION}/events?{SCOPE}&limit=1",
                adapter.base
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::BAD_GATEWAY);
    }
    for (status, body) in [
        (200, "{".to_owned()),
        (200, "x".repeat(1_100_000)),
        (500, "upstream failed".to_owned()),
        (501, "unsupported".to_owned()),
    ] {
        *replies.lock().unwrap() = (status, body);
        let response = client
            .get(format!(
                "{}/dc/v1/sessions/{SESSION}/events?{SCOPE}",
                adapter.base
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::BAD_GATEWAY);
    }
    upstream.task.abort();
    let response = client
        .get(format!(
            "{}/dc/v1/sessions/{SESSION}/events?{SCOPE}",
            adapter.base
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::BAD_GATEWAY);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires explicit loopback DECEPTICON_TEST_TRANSCRIPT_POSTGRES_URL to dc_transcript_test* database"]
async fn dc_v1_transcript_postgres_projection() {
    use futures::FutureExt;
    use std::panic::AssertUnwindSafe;
    let uri = std::env::var("DECEPTICON_TEST_TRANSCRIPT_POSTGRES_URL")
        .expect("supply synthetic local database URL explicitly");
    let mut scoped = url::Url::parse(&uri).unwrap();
    assert!(matches!(
        scoped.host_str(),
        Some("127.0.0.1" | "localhost" | "[::1]" | "::1")
    ));
    assert!(
        scoped
            .path()
            .trim_start_matches('/')
            .starts_with("dc_transcript_test")
    );
    assert!(
        !scoped.query_pairs().any(|(key, _)| key == "options"),
        "fixture controls its own schema search_path"
    );
    let (admin, connection) = tokio_postgres::connect(&uri, tokio_postgres::NoTls)
        .await
        .unwrap();
    let connection = tokio::spawn(connection);
    let schema = format!("dc_transcript_{}", uuid::Uuid::new_v4().simple());
    admin
        .batch_execute(&format!("CREATE SCHEMA {schema}"))
        .await
        .unwrap();
    scoped
        .query_pairs_mut()
        .append_pair("options", &format!("-csearch_path={schema}"));
    let result = AssertUnwindSafe(async {
        let mut app = source(None).await;
        let meta = quantum_agent_api::pg::PgMeta::connect(scoped.as_str(), 2).await.unwrap();
        let saver = quantum_agent_checkpoint_postgres::PgSaver::on_pool(meta.saver_pool());
        saver.setup().await.unwrap();
        let state = Arc::get_mut(&mut app).unwrap();
        state.meta = Arc::new(meta);
        state.saver = Saver::new(saver);
        bound(&app, SESSION).await;
        let server = serve_source(app.clone()).await;
        let client = reqwest::Client::new();
        assert_eq!(page(&client, &server, 0, 1).await["events"], json!([]));
        let foreign = client.get(format!("{}/dc/v1/sessions/{SESSION}/events?engagement=foreign&workspace=/synthetic/workspace", server.base)).send().await.unwrap();
        assert_eq!(foreign.status(), reqwest::StatusCode::NOT_FOUND);
        verify_delta_history(&app, &server).await;
        let messages = encoded(json!([
            {"type":"human","content":"old".repeat(200_000)},
            {"type":"ai","content":"next".repeat(150_000)},
        ]));
        seed(&app, SESSION, messages, Some(Typed::msgpack(&json!({"file":"f".repeat(1_100_000)})))).await;
        assert_eq!(page(&client, &server, 0, 1).await["events"][0]["type"], "human");
        assert_eq!(page(&client, &server, 1, 1).await["events"][0]["type"], "ai");
        assert_eq!(page(&client, &server, 2, 1).await["events"], json!([]));
        assert_eq!(page(&client, &server, u64::MAX, 1).await["next_index"], u64::MAX);
        // Immutable blob versions must remain authoritative even as latest advances.
        let writer_app = app.clone();
        let writer = tokio::spawn(async move {
            for generation in 0..8 {
                let tag = if generation % 2 == 0 { "a" } else { "b" };
                seed(&writer_app, SESSION, encoded(json!([
                    {"content":tag.repeat(400_000)}, {"content":tag.repeat(400_000)},
                ])), None).await;
                tokio::task::yield_now().await;
            }
        });
        for _ in 0..8 {
            let result = page(&client, &server, 0, 2).await;
            let events = result["events"].as_array().unwrap();
            if events.len() == 2 {
                let first = events[0]["content"].as_str().unwrap();
                let second = events[1]["content"].as_str().unwrap();
                assert!((first.starts_with("old") && second.starts_with("next")) || first.as_bytes()[0] == second.as_bytes()[0]);
            }
        }
        writer.await.unwrap();
        let final_page = page(&client, &server, 0, 2).await;
        assert_eq!(final_page["events"].as_array().unwrap().len(), 2);
        assert_eq!(final_page["events"][0]["content"], final_page["events"][1]["content"]);
        // Corrupt unrelated files cannot affect an authoritative message-only read.
        seed(&app, SESSION, encoded(json!([{"content":"survives"}])), Some(Typed::new("msgpack", vec![0xc1; 1_100_000]))).await;
        assert_eq!(page(&client, &server, 0, 1).await["events"][0]["content"], "survives");
    }).catch_unwind().await;
    admin
        .batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
        .await
        .unwrap();
    drop(admin);
    connection.abort();
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}
