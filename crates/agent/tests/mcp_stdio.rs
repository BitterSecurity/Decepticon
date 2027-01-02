use std::process::Stdio;
use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

#[derive(Clone, Default)]
struct MockState {
    searches: Arc<Mutex<Vec<Value>>>,
}

async fn assistants_search(State(state): State<MockState>, Json(body): Json<Value>) -> Json<Value> {
    state.searches.lock().unwrap().push(body.clone());
    let offset = body.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
    let limit = body.get("limit").and_then(Value::as_u64).unwrap_or(10) as usize;
    let all: Vec<Value> = (0..12)
        .map(|index| {
            json!({
                "assistant_id": format!("a-{index}"),
                "graph_id": format!("graph-{index}"),
                "name": format!("graph-{index}")
            })
        })
        .collect();
    Json(json!(
        all.into_iter().skip(offset).take(limit).collect::<Vec<_>>()
    ))
}

async fn bundles() -> Json<Value> {
    Json(json!({
        "bundles": [{"name": "standard", "enabled": true, "graphs": ["decepticon"]}],
        "toggle_supported": false
    }))
}

async fn spawn_mock() -> (String, MockState) {
    let state = MockState::default();
    let app = Router::new()
        .route("/assistants/search", post(assistants_search))
        .route("/_decepticon/bundles", get(bundles))
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{address}"), state)
}

async fn rpc(
    stdin: &mut tokio::process::ChildStdin,
    stdout: &mut BufReader<tokio::process::ChildStdout>,
    body: Value,
) -> Value {
    stdin
        .write_all(format!("{body}\n").as_bytes())
        .await
        .unwrap();
    stdin.flush().await.unwrap();
    let mut line = String::new();
    stdout.read_line(&mut line).await.unwrap();
    serde_json::from_str(&line).unwrap()
}

#[tokio::test]
async fn stdio_initialize_lists_tools_and_pages_graphs() {
    let (api, state) = spawn_mock().await;
    let mut child = Command::new(env!("CARGO_BIN_EXE_decepticon-mcp"))
        .args(["--transport", "stdio"])
        .env("DECEPTICON_API_URL", &api)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    let initialized = rpc(
        &mut stdin,
        &mut stdout,
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"test","version":"0"}}}),
    )
    .await;
    assert_eq!(initialized["result"]["serverInfo"]["name"], "decepticon");

    stdin
        .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n")
        .await
        .unwrap();

    let listed = rpc(
        &mut stdin,
        &mut stdout,
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
    )
    .await;
    let names: Vec<String> = listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(names.len(), 21);
    assert!(names.contains(&"decepticon_list_graphs".into()));
    assert!(names.contains(&"decepticon_plugin_enable".into()));
    assert!(names.contains(&"decepticon_blue_status".into()));
    let search = listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "decepticon_blue_search")
        .unwrap();
    assert_eq!(search["inputSchema"]["required"], json!(["field", "value"]));
    assert_ne!(search["description"], "decepticon_blue_search");

    let graphs = rpc(
        &mut stdin,
        &mut stdout,
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"decepticon_list_graphs","arguments":{}}}),
    )
    .await;
    assert_eq!(graphs["result"]["isError"], false);
    let payload = graphs["result"]["structuredContent"].as_array().unwrap();
    assert_eq!(payload.len(), 12);
    let searches = state.searches.lock().unwrap().clone();
    assert!(searches.iter().any(|body| body["limit"] == 100));

    let bundles = rpc(
        &mut stdin,
        &mut stdout,
        json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"decepticon_plugin_bundles","arguments":{}}}),
    )
    .await;
    assert_eq!(
        bundles["result"]["structuredContent"]["toggle_supported"],
        false
    );

    let enable = rpc(
        &mut stdin,
        &mut stdout,
        json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"decepticon_plugin_enable","arguments":{"name":"plugins"}}}),
    )
    .await;
    assert_eq!(enable["result"]["isError"], true);
    let error = enable["result"]["structuredContent"]["error"]
        .as_str()
        .unwrap();
    assert!(error.contains("unavailable"));

    let disable = rpc(
        &mut stdin,
        &mut stdout,
        json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"decepticon_plugin_disable","arguments":{"name":"plugins"}}}),
    )
    .await;
    assert_eq!(disable["result"]["isError"], true);
    let disable_error = disable["result"]["structuredContent"]["error"]
        .as_str()
        .unwrap();
    assert!(disable_error.contains("unavailable"));

    drop(stdin);
    let _ = child.kill().await;
}

#[tokio::test]
async fn streamable_http_requires_auth_off_loopback() {
    let output = Command::new(env!("CARGO_BIN_EXE_decepticon-mcp"))
        .args([
            "--transport",
            "streamable-http",
            "--host",
            "0.0.0.0",
            "--port",
            "18765",
        ])
        .env_remove("DECEPTICON_MCP_TOKEN")
        .output()
        .await
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("non-loopback"));
    assert!(output.stdout.is_empty());
}
