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

fn strip_runtime_env(command: &mut Command) {
    for (name, _) in std::env::vars_os() {
        let Some(name_text) = name.to_str() else {
            continue;
        };
        if name_text.starts_with("DECEPTICON_")
            || name_text.starts_with("QUANTUM_AGENT_")
            || name_text.starts_with("BLUE_")
            || matches!(
                name_text,
                "DATABASE_URI"
                    | "POSTGRES_URI"
                    | "PORT"
                    | "AUTOBOT_MODEL"
                    | "AUTOBOT_BUDGET_TOKENS"
            )
        {
            command.env_remove(name);
        }
    }
}

fn spawn_server(extra: &[(&str, &str)]) -> (Server, String, tempfile::TempDir, std::path::PathBuf) {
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
    strip_runtime_env(&mut command);
    command
        .env("DECEPTICON_QUANTUM_MODEL_BASE_URL", "http://127.0.0.1:1/v1")
        .env("DECEPTICON_QUANTUM_MODEL_KEY_FILE", &key_file)
        .env("DECEPTICON_QUANTUM_PLANNING_ROOT", temp.path())
        .env("DECEPTICON_FORCED_MODEL", "test-only-model")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(fs::File::create(&stderr_file).unwrap()));
    for (name, value) in extra {
        command.env(name, value);
    }
    let child = command.spawn().unwrap();
    (
        Server(child),
        format!("http://127.0.0.1:{port}"),
        temp,
        stderr_file,
    )
}

async fn wait_until_ok(server: &mut Server, base: &str, stderr_file: &std::path::Path) {
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(2))
        .build()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(status) = server.0.try_wait().unwrap() {
            panic!(
                "server exited before /ok with {status}: {}",
                fs::read_to_string(stderr_file).unwrap_or_default()
            );
        }
        if let Ok(response) = client.get(format!("{base}/ok")).send().await {
            assert_eq!(response.status(), reqwest::StatusCode::OK);
            return;
        }
        assert!(
            Instant::now() < deadline,
            "server did not serve /ok: {}",
            fs::read_to_string(stderr_file).unwrap_or_default()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn assistant_graph_ids(base: &str) -> Vec<String> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let response = client
        .post(format!("{base}/assistants/search"))
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let assistants: Value = response.json().await.unwrap();
    assistants
        .as_array()
        .unwrap_or_else(|| panic!("assistants search is not an array: {assistants}"))
        .iter()
        .filter_map(|item| item["graph_id"].as_str().map(str::to_owned))
        .collect()
}

#[tokio::test]
async fn blue_off_does_not_advertise_autobot() {
    let (mut server, base, _temp, stderr_file) = spawn_server(&[]);
    wait_until_ok(&mut server, &base, &stderr_file).await;
    let graphs = assistant_graph_ids(&base).await;
    assert!(
        !graphs.iter().any(|graph| graph == "autobot"),
        "Blue off still advertised autobot: {graphs:?}"
    );
    assert!(
        graphs.iter().any(|graph| graph == "decepticon"),
        "Red graph missing while Blue is off: {graphs:?}"
    );
}

#[tokio::test]
async fn blue_on_without_a_model_exits_before_serve() {
    let (mut server, base, _temp, stderr_file) = spawn_server(&[("DECEPTICON_ENABLE_BLUE", "1")]);
    let deadline = Instant::now() + Duration::from_secs(15);
    let status = loop {
        if let Some(status) = server.0.try_wait().unwrap() {
            break status;
        }
        if reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_millis(200))
            .build()
            .unwrap()
            .get(format!("{base}/ok"))
            .send()
            .await
            .is_ok()
        {
            panic!(
                "Blue on without a model served /ok: {}",
                fs::read_to_string(&stderr_file).unwrap_or_default()
            );
        }
        assert!(
            Instant::now() < deadline,
            "server stayed up without a Blue model: {}",
            fs::read_to_string(&stderr_file).unwrap_or_default()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert!(
        !status.success(),
        "Blue on without a model exited 0: {}",
        fs::read_to_string(&stderr_file).unwrap_or_default()
    );
    let stderr = fs::read_to_string(&stderr_file).unwrap_or_default();
    assert!(
        stderr.contains("DECEPTICON_BLUE_MODEL") || stderr.contains("AUTOBOT_MODEL"),
        "missing-model exit did not name the Blue model gate: {stderr}"
    );
}

#[tokio::test]
async fn blue_on_with_a_model_advertises_observation_autobot() {
    let (mut server, base, _temp, stderr_file) = spawn_server(&[
        ("DECEPTICON_ENABLE_BLUE", "1"),
        ("DECEPTICON_BLUE_MODEL", "test-only-model"),
    ]);
    wait_until_ok(&mut server, &base, &stderr_file).await;
    let graphs = assistant_graph_ids(&base).await;
    assert!(
        graphs.iter().any(|graph| graph == "autobot"),
        "Blue on did not advertise autobot: {graphs:?}"
    );
    assert!(
        graphs.iter().any(|graph| graph == "decepticon"),
        "Blue on dropped the Red graph: {graphs:?}"
    );

    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let purpose = client
        .get(format!("{base}/_decepticon/roles/autobot/purpose"))
        .send()
        .await
        .unwrap();
    assert_eq!(purpose.status(), reqwest::StatusCode::OK);
    assert_eq!(
        purpose.json::<Value>().await.unwrap(),
        json!({"role": "autobot", "purpose": "observation"})
    );
}
