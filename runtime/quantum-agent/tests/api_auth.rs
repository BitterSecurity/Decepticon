//! HTTP authentication, bind guard, and CORS defaults for the Quantum API.

use std::{
    fs,
    net::TcpListener,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

use reqwest::StatusCode;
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
            || name_text.starts_with("LANGGRAPH_")
            || matches!(
                name_text,
                "DATABASE_URI" | "POSTGRES_URI" | "PORT" | "CORS_ALLOW_ORIGINS"
            )
        {
            command.env_remove(name);
        }
    }
}

fn write_model_env(command: &mut Command, temp: &std::path::Path) {
    let key_file = temp.join("model-key");
    fs::write(&key_file, "test-only-key\n").expect("model key");
    command
        .env("DECEPTICON_QUANTUM_MODEL_BASE_URL", "http://127.0.0.1:9/v1")
        .env("DECEPTICON_QUANTUM_MODEL_KEY_FILE", &key_file)
        .env("DECEPTICON_QUANTUM_PLANNING_ROOT", temp)
        .env("DECEPTICON_FORCED_MODEL", "test-only-model")
        .env("DECEPTICON_PLUGINS", "standard");
}

fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("free port");
    listener.local_addr().expect("free address").port()
}

async fn wait_for_ok(
    client: &reqwest::Client,
    base: &str,
    server: &mut Server,
    stderr: &std::path::Path,
) {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(status) = server.0.try_wait().expect("server status") {
            panic!(
                "server exited before /ok with {status}: {}",
                fs::read_to_string(stderr).unwrap_or_default()
            );
        }
        if let Ok(response) = client.get(format!("{base}/ok")).send().await
            && response.status() == StatusCode::OK
        {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "server did not serve /ok: {}",
            fs::read_to_string(stderr).unwrap_or_default()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn token_guards_core_and_custom_routes_and_cors_is_not_wildcard() {
    let temp = tempfile::tempdir().expect("temp home");
    let stderr = temp.path().join("server-stderr");
    let port = free_port();
    let mut command = Command::new(env!("CARGO_BIN_EXE_server"));
    command.args(["--host", "127.0.0.1", "--port", &port.to_string()]);
    strip_runtime_env(&mut command);
    write_model_env(&mut command, temp.path());
    command
        .env("DECEPTICON_QUANTUM_API_TOKEN", "test-api-token")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(fs::File::create(&stderr).expect("stderr")));
    let mut server = Server(command.spawn().expect("start server"));
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(30))
        .build()
        .expect("http client");
    let base = format!("http://127.0.0.1:{port}");
    wait_for_ok(&client, &base, &mut server, &stderr).await;

    // Public liveness route stays open.
    let ok = client.get(format!("{base}/ok")).send().await.expect("/ok");
    assert_eq!(ok.status(), StatusCode::OK);

    let search = || {
        client
            .post(format!("{base}/assistants/search"))
            .json(&json!({"graph_id": "decepticon", "limit": 1}))
    };
    let unauthenticated = search().send().await.expect("search without token");
    assert_eq!(unauthenticated.status(), StatusCode::UNAUTHORIZED);

    let wrong = search()
        .header("x-api-key", "wrong-token")
        .send()
        .await
        .expect("search with wrong token");
    assert_eq!(wrong.status(), StatusCode::UNAUTHORIZED);

    let sdk_header = search()
        .header("x-api-key", "test-api-token")
        .send()
        .await
        .expect("search with x-api-key");
    assert_eq!(sdk_header.status(), StatusCode::OK);
    let catalog: Value = sdk_header.json().await.expect("catalog json");
    assert!(
        catalog
            .as_array()
            .is_some_and(|rows| rows.iter().any(|row| row["graph_id"] == "decepticon")),
        "catalog: {catalog}"
    );

    let bearer = search()
        .header("authorization", "Bearer test-api-token")
        .send()
        .await
        .expect("search with bearer");
    assert_eq!(bearer.status(), StatusCode::OK);

    // Thread creation with a caller-claimed workspace requires the token.
    let thread_body = json!({
        "metadata": {
            "engagement_name": "claimed-engagement",
            "workspace_path": "/workspace/claimed-engagement",
            "assistantId": "decepticon"
        }
    });
    let no_token_thread = client
        .post(format!("{base}/threads"))
        .json(&thread_body)
        .send()
        .await
        .expect("thread without token");
    assert_eq!(no_token_thread.status(), StatusCode::UNAUTHORIZED);

    let with_token_thread = client
        .post(format!("{base}/threads"))
        .header("x-api-key", "test-api-token")
        .json(&thread_body)
        .send()
        .await
        .expect("thread with token");
    assert_eq!(with_token_thread.status(), StatusCode::OK);

    // Custom operator routes (/dc/v1 and /_decepticon/*) require the same token.
    let custom_no_token = client
        .get(format!("{base}/dc/v1/engagements"))
        .send()
        .await
        .expect("dc/v1 without token");
    assert_eq!(custom_no_token.status(), StatusCode::UNAUTHORIZED);
    let custom_with_token = client
        .get(format!("{base}/dc/v1/engagements"))
        .header("x-api-key", "test-api-token")
        .send()
        .await
        .expect("dc/v1 with token");
    assert_eq!(custom_with_token.status(), StatusCode::OK);

    // Browser origins are no longer answered with wildcard CORS.
    let preflight = client
        .request(reqwest::Method::OPTIONS, format!("{base}/threads"))
        .header("origin", "https://evil.example")
        .header("access-control-request-method", "POST")
        .header(
            "access-control-request-headers",
            "content-type,authorization",
        )
        .send()
        .await
        .expect("cors preflight");
    assert_eq!(preflight.status(), StatusCode::BAD_REQUEST);
    assert!(
        preflight
            .headers()
            .get("access-control-allow-origin")
            .is_none()
    );

    let origin_response = search()
        .header("x-api-key", "test-api-token")
        .header("origin", "https://evil.example")
        .send()
        .await
        .expect("search with origin");
    assert_eq!(origin_response.status(), StatusCode::OK);
    assert!(
        origin_response
            .headers()
            .get("access-control-allow-origin")
            .is_none()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn non_loopback_bind_without_token_refuses_to_start() {
    let temp = tempfile::tempdir().expect("temp home");
    for hosts in [
        vec!["--host", "0.0.0.0"],
        vec!["--host", "127.0.0.1", "--host", "0.0.0.0"],
    ] {
        let port = free_port();
        let mut command = Command::new(env!("CARGO_BIN_EXE_server"));
        command.args(&hosts).args(["--port", &port.to_string()]);
        strip_runtime_env(&mut command);
        write_model_env(&mut command, temp.path());
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        let mut child = command.spawn().expect("start server");
        let deadline = Instant::now() + Duration::from_secs(30);
        let status = loop {
            if let Some(status) = child.try_wait().expect("server status") {
                break status;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                panic!("server did not refuse an unauthenticated non-loopback bind");
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        };
        let mut stderr = String::new();
        if let Some(mut pipe) = child.stderr.take() {
            use std::io::Read;
            let _ = pipe.read_to_string(&mut stderr);
        }
        assert!(!status.success(), "server unexpectedly started: {stderr}");
        assert!(
            stderr.contains("DECEPTICON_QUANTUM_API_TOKEN"),
            "startup error should name the token variable: {stderr}"
        );
    }
}
