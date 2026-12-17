use std::{
    io::{BufRead, BufReader, Write},
    net::Ipv4Addr,
    path::Path,
    process::Stdio,
    sync::mpsc,
    time::Duration,
};

use decepticon_quantum_runtime::{
    work_service::{
        self, FirstMessageView, IntakeTurnView, RoeApprovalView, RoeCandidateView, WorkView,
    },
    work_store::{ExecutionIntent, WorkStore},
};
use reqwest::{Client, StatusCode};
use serde_json::json;
use tokio::task::JoinHandle;

const SECRET: [u8; 32] = [0x42; 32];

#[tokio::test]
async fn roe_http_requires_host_token_and_binds_preview_to_approval() {
    let home = tempfile::tempdir().unwrap();
    let store = WorkStore::open(home.path()).await.unwrap();
    let work = store
        .create_from_first_message("first", "Assess example.test")
        .await
        .unwrap();
    store.provision(&work.id).await.unwrap();
    let turn = store
        .claim_intake_turn(&work.id, "synthetic-model")
        .await
        .unwrap()
        .unwrap();
    store
        .complete_intake_turn(&turn, "Confirm the authorized scope.")
        .await
        .unwrap();
    let (url, server) = serve(home.path()).await;
    let endpoint = format!("{url}/v1/works/{}/roe-candidates", work.id.as_str());
    let draft = json!({
        "client":"Synthetic client", "authorization_reference":"Synthetic authorization",
        "start_date":"2026-12-15", "end_date":"2026-12-22",
        "testing_window":"UTC window", "engagement_type":"external",
        "in_scope":["example.test"], "out_of_scope":[],
        "authorized_windows":[["2026-12-15T00:00:00Z","2026-12-22T00:00:00Z"]],
        "prohibited_actions":[], "permitted_actions":[]
    });
    assert_eq!(
        Client::new()
            .post(&endpoint)
            .json(&draft)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        client()
            .post(&endpoint)
            .json(&json!({"client":"Synthetic client"}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let proposal = json!({"draft": draft, "expected_turn": {"id": turn.id, "sequence": turn.sequence}, "expected_candidate": null});
    let candidate: RoeCandidateView = client()
        .post(&endpoint)
        .json(&proposal)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let raw = base64::Engine::decode(
        &base64::engine::general_purpose::STANDARD,
        &candidate.document_base64,
    )
    .unwrap();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&raw).unwrap()["client"],
        "Synthetic client"
    );
    let latest: RoeCandidateView = client()
        .get(format!("{endpoint}/latest"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(latest, candidate);
    assert_eq!(
        client()
            .post(&endpoint)
            .json(&proposal)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::CONFLICT
    );
    let approval_url = format!("{url}/v1/works/{}/roe-approval", work.id.as_str());
    assert_eq!(
        client().get(&approval_url).send().await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        client()
            .post(&approval_url)
            .json(&json!({"candidate_id":candidate.id,"displayed_sha":"bad"}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::CONFLICT
    );
    let newest: RoeCandidateView = client()
        .post(&endpoint)
        .json(&json!({"draft": draft, "expected_turn": {"id": turn.id, "sequence": turn.sequence}, "expected_candidate": {"id": candidate.id, "version": candidate.version}}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_ne!(newest.id, candidate.id);
    assert_eq!(
        client()
            .post(&approval_url)
            .json(&json!({"candidate_id":candidate.id,"displayed_sha":candidate.sha256}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::CONFLICT
    );
    let receipt: RoeApprovalView = client()
        .post(&approval_url)
        .json(&json!({"candidate_id":newest.id,"displayed_sha":newest.sha256}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(receipt.publication_state, "approved");
    let retry: RoeApprovalView = client()
        .post(&approval_url)
        .json(&json!({"candidate_id":newest.id,"displayed_sha":newest.sha256}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(retry, receipt);
    let recovered: RoeApprovalView = client()
        .get(&approval_url)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(recovered, receipt);
    let intent_url = format!("{url}/v1/works/{}/execution-intents", work.id.as_str());
    let stale_start = json!({
        "request_id": "start-1", "expected_candidate_id": candidate.id,
        "expected_roe_sha256": candidate.sha256,
        "expected_operator_action_id": receipt.operator_action_id,
    });
    assert_eq!(
        Client::new()
            .post(&intent_url)
            .json(&stale_start)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        client()
            .post(&intent_url)
            .json(&stale_start)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::CONFLICT
    );
    let start = json!({
        "request_id": "start-1", "expected_candidate_id": newest.id,
        "expected_roe_sha256": newest.sha256,
        "expected_operator_action_id": receipt.operator_action_id,
    });
    let intent: ExecutionIntent = client()
        .post(&intent_url)
        .json(&start)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(intent.state, "pending");
    assert_eq!(intent.candidate_id, newest.id);
    let replay: ExecutionIntent = client()
        .post(&intent_url)
        .json(&start)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(replay, intent);
    assert_eq!(
        client()
            .post(&intent_url)
            .json(
                &json!({"request_id": "start-2", "expected_candidate_id": newest.id,
                "expected_roe_sha256": newest.sha256,
                "expected_operator_action_id": receipt.operator_action_id})
            )
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::CONFLICT
    );
    server.abort();
}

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

#[tokio::test]
async fn binary_restart_marks_claimed_intake_uncertain_without_replaying() {
    let home = tempfile::tempdir().unwrap();
    let store = WorkStore::open(home.path()).await.unwrap();
    let work = store
        .create_from_first_message("first", "Assess example.com")
        .await
        .unwrap();
    store.provision(&work.id).await.unwrap();
    let claimed = store
        .claim_intake_turn(&work.id, "test-model")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(claimed.state, "running");
    drop(store);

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
        sender
            .send(BufReader::new(stdout).read_line(&mut line).map(|_| line))
            .unwrap();
    });
    let line = receiver
        .recv_timeout(Duration::from_secs(10))
        .unwrap()
        .unwrap();
    let port = serde_json::from_str::<serde_json::Value>(&line).unwrap()["port"]
        .as_u64()
        .unwrap();
    let url = format!(
        "http://127.0.0.1:{port}/v1/works/{}/intake-turns",
        work.id.as_str()
    );
    let turns: Vec<serde_json::Value> = client()
        .get(url)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0]["state"], "uncertain");
    assert_eq!(turns[0]["assistant_content"], serde_json::Value::Null);
    child.kill().unwrap();
    child.wait().unwrap();
}
