use std::{
    io::{BufRead, BufReader, Write},
    net::Ipv4Addr,
    path::Path,
    process::Stdio,
    sync::mpsc,
    time::Duration,
};

use decepticon_quantum_runtime::{
    work_service::{self, FirstMessageView, IntakeTurnView, WorkView},
    work_store::WorkStore,
};
use reqwest::{Client, StatusCode};
use serde_json::json;
use tokio::task::JoinHandle;

const SECRET: [u8; 32] = [0x42; 32];

async fn serve(home: &Path) -> (String, JoinHandle<()>) {
    let store = WorkStore::open(home).await.expect("open work store");
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .expect("bind loopback");
    let url = format!("http://{}", listener.local_addr().expect("address"));
    let task = tokio::spawn(async move {
        axum::serve(listener, work_service::router(store, SECRET))
            .await
            .expect("serve work protocol");
    });
    (url, task)
}

fn client() -> Client {
    Client::builder()
        .default_headers({
            let mut headers = reqwest::header::HeaderMap::new();
            headers.insert(
                "x-decepticon-work-auth",
                data_encoding::HEXLOWER.encode(&SECRET).parse().unwrap(),
            );
            headers
        })
        .build()
        .unwrap()
}

#[tokio::test]
async fn private_intake_turn_protocol_replays_one_bounded_page() {
    let home = tempfile::tempdir().unwrap();
    let (url, server) = serve(home.path()).await;
    let client = client();
    let work: WorkView = client
        .post(format!("{url}/v1/works"))
        .json(&json!({"request_id":"create", "first_message":"Assess example.com"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let turns_url = format!("{url}/v1/works/{}/intake-turns", work.id);
    assert_eq!(
        client
            .post(&turns_url)
            .json(&json!({"request_id":"second", "content":"Exclude staging"}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::CONFLICT
    );
    client
        .post(format!("{url}/v1/works/{}/provision", work.id))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let denied = Client::new().get(&turns_url).send().await.unwrap();
    assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);
    let second: IntakeTurnView = client
        .post(&turns_url)
        .json(&json!({"request_id":"second", "content":"Exclude staging"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(second.state, "pending");
    let retry: IntakeTurnView = client
        .post(&turns_url)
        .json(&json!({"request_id":"second", "content":"Exclude staging"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(retry, second);
    assert_eq!(
        client
            .post(&turns_url)
            .json(&json!({"request_id":"second", "content":"Include staging"}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::CONFLICT
    );
    let first_page: Vec<IntakeTurnView> = client
        .get(&turns_url)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(first_page.len(), 1);
    assert_eq!(first_page[0].user_content, "Assess example.com");
    server.abort();
    server.await.unwrap_err();
    let (url, server) = serve(home.path()).await;
    let next_page: Vec<IntakeTurnView> = client
        .get(format!(
            "{url}/v1/works/{}/intake-turns?after_sequence={}",
            work.id, first_page[0].sequence
        ))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(next_page.len(), 1);
    assert_eq!(next_page[0], second);
    server.abort();
}

#[tokio::test]
async fn localhost_protocol_persists_first_turn_and_recovers_independent_works() {
    let home = tempfile::tempdir().unwrap();
    let (url, server) = serve(home.path()).await;
    let authorized = client();
    let unauthenticated = Client::new();

    let denied = unauthenticated
        .get(format!("{url}/v1/works"))
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);
    let denied_create = unauthenticated
        .post(format!("{url}/v1/works"))
        .json(&json!({"request_id":"blocked","first_message":"must not persist"}))
        .send()
        .await
        .unwrap();
    assert_eq!(denied_create.status(), StatusCode::UNAUTHORIZED);

    let create_url = format!("{url}/v1/works");
    let first = json!({"request_id":"first", "first_message":"Assess example.com"});
    let created: WorkView = authorized
        .post(&create_url)
        .json(&first)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(created.state, "provisioning");
    assert_eq!(created.title, "Assess example.com");
    let retry: WorkView = authorized
        .post(&create_url)
        .json(&first)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(retry, created);
    let conflict = authorized
        .post(&create_url)
        .json(&json!({"request_id":"first", "first_message":"Changed target"}))
        .send()
        .await
        .unwrap();
    assert_eq!(conflict.status(), StatusCode::CONFLICT);

    let second: WorkView = authorized
        .post(&create_url)
        .json(&json!({"request_id":"second", "first_message":"Review second.test"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_ne!(second.id, created.id);
    let first_message: FirstMessageView = authorized
        .get(format!("{url}/v1/works/{}/first-message", created.id))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(first_message.content, "Assess example.com");
    assert_eq!(first_message.work_id, created.id);

    let provisioned: WorkView = authorized
        .post(format!("{url}/v1/works/{}/provision", created.id))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(provisioned.state, "interviewing");
    let again: WorkView = authorized
        .post(format!("{url}/v1/works/{}/provision", created.id))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(again, provisioned);

    server.abort();
    server.await.unwrap_err();
    let (url, server) = serve(home.path()).await;
    let works: Vec<WorkView> = authorized
        .get(format!("{url}/v1/works?limit=100&offset=0"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(works.len(), 2);
    assert!(works.contains(&provisioned));
    assert!(works.contains(&second));
    let recovered: WorkView = authorized
        .get(format!("{url}/v1/works/{}", created.id))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(recovered, provisioned);
    let second_message: FirstMessageView = authorized
        .get(format!("{url}/v1/works/{}/first-message", second.id))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(second_message.content, "Review second.test");
    assert_eq!(second_message.work_id, second.id);
    assert_ne!(second_message.id, first_message.id);
    server.abort();
}

#[cfg(any(target_os = "linux", windows))]
#[test]
fn binary_reports_attach_endpoint_without_opening_the_work_store() {
    let home = tempfile::tempdir().unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_work_server"))
        .args(["--attach-endpoint", "--home", home.path().to_str().unwrap()])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(output.status.success());
    let reported: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    #[cfg(target_os = "linux")]
    let expected = decepticon_quantum_runtime::local_attach::linux_endpoint(home.path())
        .unwrap()
        .to_string_lossy()
        .into_owned();
    #[cfg(windows)]
    let expected = decepticon_quantum_runtime::local_attach::windows_endpoint(home.path()).unwrap();
    assert_eq!(reported["endpoint"], expected);
    assert!(!home.path().join("state").exists());
}

#[tokio::test]
async fn binary_starts_after_exact_stdin_secret_and_accepts_escaped_message() {
    let home = tempfile::tempdir().unwrap();
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_work_server"))
        .args(["--home", home.path().to_str().unwrap(), "--port", "0"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(&SECRET).unwrap();
    let stdout = child.stdout.take().unwrap();
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        let result = BufReader::new(stdout).read_line(&mut line).map(|_| line);
        sender.send(result).unwrap();
    });
    let line = match receiver.recv_timeout(Duration::from_secs(10)) {
        Ok(Ok(line)) => line,
        other => {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("no bounded port announcement: {other:?}");
        }
    };
    assert!(line.len() <= 32, "port announcement must be bounded");
    let port = serde_json::from_str::<serde_json::Value>(&line).unwrap()["port"]
        .as_u64()
        .unwrap();
    assert!((1..=65535).contains(&port));
    let url = format!("http://127.0.0.1:{port}/v1/works");
    let client = client();
    let mut ready = false;
    for _ in 0..100 {
        if let Ok(response) = client.get(&url).send().await {
            assert_eq!(response.status(), StatusCode::OK);
            ready = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(ready, "binary did not start after stdin EOF");
    let message = format!("start{}end", "\u{0001}".repeat(180_000));
    let response = client
        .post(&url)
        .json(&json!({"request_id":"escaped", "first_message":message}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let oversized = client
        .post(&url)
        .body(vec![b'x'; 6 * 1_048_576 + 1_025])
        .send()
        .await
        .unwrap();
    assert_eq!(oversized.status(), StatusCode::PAYLOAD_TOO_LARGE);
    let escaped_request_id = "\\u0061".repeat(128);
    let escaped_message = "\\u0041".repeat(1_048_576);
    let boundary_json = format!(
        "{{\"request_id\":\"{escaped_request_id}\",\"first_message\":\"{escaped_message}\"}}"
    );
    assert!(boundary_json.len() > 6 * 1_048_576 + 512);
    let boundary = client
        .post(&url)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(boundary_json)
        .send()
        .await
        .unwrap();
    assert_eq!(boundary.status(), StatusCode::OK);
    let boundary_work: WorkView = boundary.json().await.unwrap();
    assert_eq!(boundary_work.title, "A".repeat(80));
    child.kill().unwrap();
    child.wait().unwrap();

    let mut invalid = std::process::Command::new(env!("CARGO_BIN_EXE_work_server"))
        .args(["--home", home.path().to_str().unwrap(), "--port", "0"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    invalid.stdin.take().unwrap().write_all(&[7; 31]).unwrap();
    assert!(!invalid.wait().unwrap().success());
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn local_socket_reuses_work_routes_without_bearer_token() {
    let home = tempfile::tempdir().unwrap();
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_work_server"))
        .args(["--home", home.path().to_str().unwrap(), "--port", "0"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(&SECRET).unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert!(line.contains("port"));
    let socket = decepticon_quantum_runtime::local_attach::linux_endpoint(home.path()).unwrap();
    let client = reqwest::Client::builder()
        .unix_socket(socket.as_path())
        .build()
        .unwrap();
    let base = "http://localhost/v1/works";
    let first = client
        .post(base)
        .json(&json!({"request_id":"socket-first", "first_message":"Assess example.org"}))
        .send()
        .await
        .unwrap();
    assert_eq!(first.status(), StatusCode::OK);
    let work: serde_json::Value = first.json().await.unwrap();
    let listed: serde_json::Value = client.get(base).send().await.unwrap().json().await.unwrap();
    assert_eq!(listed[0]["id"], work["id"]);
    let second = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "local_socket_external_client_helper"])
        .env("DECEPTICON_TEST_WORK_SOCKET", &socket)
        .env("DECEPTICON_TEST_WORK_ID", work["id"].as_str().unwrap())
        .output()
        .unwrap();
    assert!(
        second.status.success(),
        "{}",
        String::from_utf8_lossy(&second.stderr)
    );
    assert!(String::from_utf8_lossy(&second.stdout).contains("1 passed"));
    child.kill().unwrap();
    child.wait().unwrap();
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn local_socket_external_client_helper() {
    let Ok(socket) = std::env::var("DECEPTICON_TEST_WORK_SOCKET") else {
        return;
    };
    let id = std::env::var("DECEPTICON_TEST_WORK_ID").unwrap();
    let client = reqwest::Client::builder()
        .unix_socket(socket)
        .build()
        .unwrap();
    let reopened: serde_json::Value = client
        .get(format!("http://localhost/v1/works/{id}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(reopened["id"], id);
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn long_home_keeps_legacy_http_and_short_attach_path() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("a".repeat(70)).join("b".repeat(70));
    std::fs::create_dir_all(&home).unwrap();
    assert!(home.as_os_str().len() > 108);
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_work_server"))
        .args(["--home", home.to_str().unwrap(), "--port", "0"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(&SECRET).unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let port = serde_json::from_str::<serde_json::Value>(&line).unwrap()["port"]
        .as_u64()
        .unwrap();
    let http = client()
        .get(format!("http://127.0.0.1:{port}/v1/works"))
        .send()
        .await
        .unwrap();
    assert_eq!(http.status(), StatusCode::OK);
    let socket = decepticon_quantum_runtime::local_attach::linux_endpoint(&home).unwrap();
    assert!(socket.as_os_str().len() < 108);
    let attached = reqwest::Client::builder()
        .unix_socket(socket.as_path())
        .build()
        .unwrap()
        .get("http://localhost/v1/works")
        .send()
        .await
        .unwrap();
    assert_eq!(attached.status(), StatusCode::OK);
    child.kill().unwrap();
    child.wait().unwrap();
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn occupied_attach_socket_does_not_block_authenticated_http() {
    use std::io::Read as _;

    let home = tempfile::tempdir().unwrap();
    let socket = decepticon_quantum_runtime::local_attach::linux_endpoint(home.path()).unwrap();
    let other = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_work_server"))
        .args(["--home", home.path().to_str().unwrap(), "--port", "0"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(&SECRET).unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let port = serde_json::from_str::<serde_json::Value>(&line).unwrap()["port"]
        .as_u64()
        .unwrap();
    let response = client()
        .get(format!("http://127.0.0.1:{port}/v1/works"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    child.kill().unwrap();
    child.wait().unwrap();
    let mut stderr = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    assert!(stderr.contains("local Work attach unavailable"));
    drop(other);
    std::fs::remove_file(socket).unwrap();
}

#[cfg(windows)]
#[tokio::test]
async fn local_named_pipe_reuses_work_routes_without_bearer_token() {
    let home = tempfile::tempdir().unwrap();
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_work_server"))
        .args(["--home", home.path().to_str().unwrap(), "--port", "0"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(&SECRET).unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert!(line.contains("port"));
    let pipe = decepticon_quantum_runtime::local_attach::windows_endpoint(home.path()).unwrap();
    let client = reqwest::Client::builder()
        .windows_named_pipe(pipe)
        .build()
        .unwrap();
    let created: serde_json::Value = client
        .post("http://localhost/v1/works")
        .json(&json!({"request_id":"pipe-first", "first_message":"Assess example.org"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let listed: serde_json::Value = client
        .get("http://localhost/v1/works")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(listed[0]["id"], created["id"]);
    let rival = WorkStore::open(home.path()).await.unwrap();
    assert!(matches!(
        rival.acquire_server_lease(),
        Err(decepticon_quantum_runtime::work_store::WorkStoreError::ServerAlreadyRunning)
    ));
    child.kill().unwrap();
    child.wait().unwrap();
}
