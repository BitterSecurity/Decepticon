use std::process::Command;

use decepticon_quantum_runtime::operator_api;
use serde_json::Value;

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
