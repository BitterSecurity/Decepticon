use std::process::Command;

use decepticon_quantum_runtime::operator_api;
use serde_json::{Value, json};

#[tokio::test(flavor = "multi_thread")]
async fn binary_reads_the_real_quantum_operator_contract() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(listener, operator_api::routes([]))
            .await
            .unwrap();
    });

    let binary = env!("CARGO_BIN_EXE_quantum_local");
    let protocol = Command::new(binary)
        .args(["--api-url", &url, "protocol"])
        .output()
        .unwrap();
    assert!(
        protocol.status.success(),
        "{}",
        String::from_utf8_lossy(&protocol.stderr)
    );
    let protocol: Value = serde_json::from_slice(&protocol.stdout).unwrap();
    assert_eq!(protocol["schemaVersion"], 1);
    assert_eq!(protocol["runtime"], "quantum-rust");

    let inventory = Command::new(binary)
        .args(["--api-url", &url, "bundles"])
        .output()
        .unwrap();
    assert!(
        inventory.status.success(),
        "{}",
        String::from_utf8_lossy(&inventory.stderr)
    );
    let inventory: Value = serde_json::from_slice(&inventory.stdout).unwrap();
    assert_eq!(inventory["bundles"][0]["name"], "standard");
    assert_eq!(inventory["toggle_supported"], false);
    assert!(inventory["resolution"]["source"].as_str().is_some());
    assert!(inventory["resolution"]["enabled"].as_array().is_some());
    server.abort();
}

#[test]
fn binary_refuses_non_loopback_before_network_access() {
    let output = Command::new(env!("CARGO_BIN_EXE_quantum_local"))
        .args(["--api-url", "http://example.com:8000", "protocol"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("loopback IP literal"));
    assert!(output.stdout.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn binary_pages_real_quantum_thread_records_without_exposing_private_metadata() {
    let router = quantum_agent_api::app(quantum_agent_api::ServerConfig::in_memory(
        quantum_agent_api::GraphRegistry::new(),
    ))
    .await
    .merge(operator_api::routes([]));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let client = reqwest::Client::new();
    let owned = [
        "c7d9c82f-8e31-447f-834e-f014bb13f0c0",
        "2e4e8c1f-e9c0-4f5a-852f-ae4b2c2abb1f",
    ];
    for id in owned {
        let response = client
            .post(format!("{url}/threads"))
            .json(&json!({
                "thread_id": id,
                "metadata": {
                    "engagement_name": "local-review",
                    "assistantId": "decepticon",
                    "title": "private target detail",
                    "workspace_path": "/private/workspace"
                }
            }))
            .send()
            .await
            .unwrap();
        assert!(response.status().is_success(), "{response:?}");
    }
    let foreign = client
        .post(format!("{url}/threads"))
        .json(&json!({
            "thread_id": "ac8d3ad7-02f4-4df2-ae77-e8f113ab01a0",
            "metadata": {"engagement_name": "foreign", "assistantId": "soundwave"}
        }))
        .send()
        .await
        .unwrap();
    assert!(foreign.status().is_success());
    let other_workspace = client
        .post(format!("{url}/threads"))
        .json(&json!({
            "thread_id": "d011b29e-3ab3-4082-bc47-1fbda29ac1a4",
            "metadata": {
                "engagement_name": "local-review",
                "workspace_path": "/other/workspace",
                "assistantId": "decepticon"
            }
        }))
        .send()
        .await
        .unwrap();
    assert!(other_workspace.status().is_success());
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    let touched = client
        .patch(format!("{url}/threads/{}", owned[0]))
        .json(&json!({"metadata": {"title": "private updated target"}}))
        .send()
        .await
        .unwrap();
    assert!(touched.status().is_success());
    let before = client
        .post(format!("{url}/threads/search"))
        .json(&json!({"limit": 10}))
        .send()
        .await
        .unwrap()
        .json::<Vec<Value>>()
        .await
        .unwrap();
    assert_eq!(before.len(), 4);

    let binary = env!("CARGO_BIN_EXE_quantum_local");
    let mut observed = Vec::new();
    for offset in ["0", "1"] {
        let output = Command::new(binary)
            .args([
                "--api-url",
                &url,
                "sessions",
                "--engagement",
                "local-review",
                "--workspace-path",
                "/private/workspace",
                "--limit",
                "1",
                "--offset",
                offset,
            ])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let printed = String::from_utf8(output.stdout).unwrap();
        assert!(!printed.contains("private target detail"));
        assert!(!printed.contains("private updated target"));
        assert!(!printed.contains("/private/workspace"));
        assert!(!printed.contains("foreign"));
        let page: Value = serde_json::from_str(&printed).unwrap();
        assert_eq!(page["status"], "unverified_server_metadata");
        assert_eq!(page["engagement"], "local-review");
        assert_eq!(page["sessions"].as_array().unwrap().len(), 1);
        assert_eq!(page["nextOffset"], offset.parse::<u64>().unwrap() + 1);
        assert_eq!(page["sessions"][0]["assistantId"], "decepticon");
        observed.push(page["sessions"][0]["threadId"].as_str().unwrap().to_owned());
    }
    assert_eq!(observed, owned.map(str::to_owned));
    let empty = Command::new(binary)
        .args([
            "--api-url",
            &url,
            "sessions",
            "--engagement",
            "local-review",
            "--workspace-path",
            "/private/workspace",
            "--limit",
            "1",
            "--offset",
            "2",
        ])
        .output()
        .unwrap();
    assert!(empty.status.success());
    let empty: Value = serde_json::from_slice(&empty.stdout).unwrap();
    assert_eq!(empty["sessions"], json!([]));
    assert!(empty["nextOffset"].is_null());
    let after = client
        .post(format!("{url}/threads/search"))
        .json(&json!({"limit": 10}))
        .send()
        .await
        .unwrap()
        .json::<Vec<Value>>()
        .await
        .unwrap();
    assert_eq!(after, before);
    server.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn binary_reads_one_scoped_thread_status_without_exposing_private_state() {
    let router = quantum_agent_api::app(quantum_agent_api::ServerConfig::in_memory(
        quantum_agent_api::GraphRegistry::new(),
    ))
    .await
    .merge(operator_api::routes([]));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let client = reqwest::Client::new();
    let owned = "90d18374-4db2-4a40-9c68-a528a7900d11";
    let foreign = "ed3d9580-c690-414f-949c-85be4e42a2ab";
    let legacy = "73f163e4-72bb-4c0a-bc46-b5b487dc7ab2";
    for (id, metadata) in [
        (
            owned,
            json!({"engagement_name": "audit", "workspace_path": "/secret/workspace", "assistantId": "decepticon", "title": "private target"}),
        ),
        (
            foreign,
            json!({"engagement_name": "foreign", "workspace_path": "/secret/workspace", "assistantId": "decepticon"}),
        ),
        (
            legacy,
            json!({"engagement_name": "audit", "assistantId": "decepticon"}),
        ),
    ] {
        let response = client
            .post(format!("{url}/threads"))
            .json(&json!({"thread_id": id, "metadata": metadata}))
            .send()
            .await
            .unwrap();
        assert!(response.status().is_success(), "{response:?}");
    }
    let before = client
        .get(format!("{url}/threads/{owned}"))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(before["metadata"]["title"], "private target");

    let binary = env!("CARGO_BIN_EXE_quantum_local");
    let call = |id: &str| {
        Command::new(binary)
            .args([
                "--api-url",
                &url,
                "session",
                "--engagement",
                "audit",
                "--workspace-path",
                "/secret/workspace",
                "--thread-id",
                id,
            ])
            .output()
            .unwrap()
    };
    let owned_output = call(owned);
    assert!(
        owned_output.status.success(),
        "{}",
        String::from_utf8_lossy(&owned_output.stderr)
    );
    let printed = String::from_utf8(owned_output.stdout).unwrap();
    assert!(!printed.contains("private target"));
    assert!(!printed.contains("/secret/workspace"));
    assert!(!printed.contains("\"metadata\""));
    let status: Value = serde_json::from_str(&printed).unwrap();
    assert_eq!(status["schemaVersion"], 1);
    assert_eq!(status["status"], "unverified_server_metadata");
    assert_eq!(status["engagement"], "audit");
    assert_eq!(status["threadId"], owned);
    assert_eq!(status["assistantId"], "decepticon");
    assert_eq!(status["threadStatus"], "idle");
    assert!(status["updatedAt"].as_str().is_some());
    assert_eq!(status.as_object().unwrap().len(), 7);
    for id in [foreign, legacy] {
        let rejected = call(id);
        assert_eq!(rejected.status.code(), Some(1));
        assert!(rejected.stdout.is_empty());
    }
    let after = client
        .get(format!("{url}/threads/{owned}"))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(after, before);
    server.abort();
}
