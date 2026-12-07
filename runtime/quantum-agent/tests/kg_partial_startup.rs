use std::{
    fs,
    net::TcpListener,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

use serde_json::{Value, json};

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[tokio::test]
async fn partial_neo4j_configuration_keeps_the_real_api_available() {
    let temp = tempfile::tempdir().unwrap();
    let key_file = temp.path().join("model-key");
    let stderr_file = temp.path().join("server-stderr");
    fs::write(&key_file, "test-only-key\n").unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);

    let mut command = Command::new(env!("CARGO_BIN_EXE_server"));
    let port = port.to_string();
    command.args(["--host", "127.0.0.1", "--port", &port]);
    for (name, _) in std::env::vars_os() {
        let Some(name_text) = name.to_str() else {
            continue;
        };
        if name_text.starts_with("DECEPTICON_")
            || name_text.starts_with("QUANTUM_AGENT_")
            || matches!(name_text, "DATABASE_URI" | "POSTGRES_URI" | "PORT")
        {
            command.env_remove(name);
        }
    }
    let child = command
        .env("DECEPTICON_QUANTUM_MODEL_BASE_URL", "http://127.0.0.1:1/v1")
        .env("DECEPTICON_QUANTUM_MODEL_KEY_FILE", &key_file)
        .env("DECEPTICON_QUANTUM_PLANNING_ROOT", temp.path())
        .env("DECEPTICON_FORCED_MODEL", "test-only-model")
        .env("DECEPTICON_NEO4J_URI", "bolt://127.0.0.1:1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(fs::File::create(&stderr_file).unwrap()))
        .spawn()
        .unwrap();
    let mut server = Server(child);
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_millis(500))
        .build()
        .unwrap();
    let base = format!("http://127.0.0.1:{port}");
    let deadline = Instant::now() + Duration::from_secs(20);

    loop {
        if let Some(status) = server.0.try_wait().unwrap() {
            panic!(
                "server exited before /ok with {status}: {}",
                fs::read_to_string(&stderr_file).unwrap_or_default()
            );
        }
        if let Ok(response) = client.get(format!("{base}/ok")).send().await {
            assert_eq!(response.status(), reqwest::StatusCode::OK);
            break;
        }
        assert!(
            Instant::now() < deadline,
            "server did not serve /ok: {}",
            fs::read_to_string(&stderr_file).unwrap_or_default()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    let response = client
        .post(format!("{base}/assistants/search"))
        .json(&json!({"graph_id": "analyst"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let assistants: Value = response.json().await.unwrap();
    assert!(
        assistants
            .as_array()
            .is_some_and(|items| items.iter().any(|item| item["graph_id"] == "analyst")),
        "analyst is absent from registered assistants: {assistants}"
    );

    let stderr = fs::read_to_string(&stderr_file).unwrap();
    let diagnostic = "KG slot skipped: DECEPTICON_NEO4J_USER is missing";
    assert_eq!(stderr.matches(diagnostic).count(), 1, "{stderr}");
    assert!(!stderr.contains("bolt://127.0.0.1:1"), "{stderr}");
}
