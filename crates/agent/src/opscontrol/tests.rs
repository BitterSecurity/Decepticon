use super::*;
use crate::agent::{AgentBuild, build_agent_with_ops};
use quantum_agent_harness::agents::{AgentOpts, create_quantum_agent};
use quantum_agent_harness::prelude::{
    ChatModel, GenericFakeChatModel, Input, ModelInfo, RunOpts, Saver, StateBackend, invoke,
};
use quantum_agent_harness::quantum_agent::checkpoint::value::BoxFut;
use quantum_agent_harness::quantum_agent_llm::chat_model::ModelRequest;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixListener;

#[tokio::test]
async fn unix_socket_round_trip_and_engagement_scoped_notifications() {
    let root = tempfile::tempdir().unwrap();
    let socket = root.path().join("ops.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let requests = Arc::new(Mutex::new(Vec::<String>::new()));
    let profile_reads = Arc::new(AtomicUsize::new(0));
    let seen = requests.clone();
    let reads = profile_reads.clone();
    let daemon = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut request = Vec::new();
            let mut buffer = [0; 4096];
            loop {
                let size = stream.read(&mut buffer).await.unwrap();
                if size == 0 {
                    break;
                }
                request.extend_from_slice(&buffer[..size]);
                if request.windows(4).any(|part| part == b"\r\n\r\n") {
                    break;
                }
            }
            if request.is_empty() {
                continue;
            }
            let line = String::from_utf8_lossy(&request)
                .lines()
                .next()
                .unwrap()
                .to_owned();
            seen.lock().unwrap().push(line.clone());
            let body = if line.contains("/v1/profiles/ad/start") {
                json!({"workload":"ad","state":"starting"})
            } else if line.contains("/v1/profiles/ad/stop") {
                json!({"workload":"ad","state":"stopped"})
            } else if line.contains("/v1/engagements/") {
                json!({"engagement":"eng 1","stopped":[]})
            } else if line.contains("/v1/profiles") {
                let read = reads.fetch_add(1, Ordering::SeqCst);
                let state = match read {
                    0 => "starting",
                    1 | 2 => "running",
                    _ => "stopped",
                };
                json!([
                    {"workload":"ad","state":state,"engagement_id":"eng-1","since":"now"},
                    {"workload":"c2-havoc","state":"running","engagement_id":"eng-2"}
                ])
            } else {
                json!({"backend":"test","allowlist":["ad"]})
            };
            let body = body.to_string();
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(response.as_bytes()).await.unwrap();
        }
    });

    let client = Arc::new(OpsClient::new(socket).unwrap());
    assert_eq!(
        client.start("ad", Some("eng 1")).await.unwrap()["state"],
        "starting"
    );
    assert_eq!(client.health().await.unwrap()["backend"], "test");
    client.stop("ad").await.unwrap();
    client.cleanup("eng 1").await.unwrap();
    let notification = Arc::new(OpsNotificationMiddleware::new(client.clone()));
    let reused_graph_notification = notification.clone();
    assert_eq!(reused_graph_notification.poll("eng-1").await, None);
    let ready = notification.poll("eng-1").await.unwrap();
    assert!(ready.contains("starting->running"));
    assert!(!ready.contains("c2-havoc"));
    assert_eq!(notification.poll("eng-1").await, None);
    assert!(
        notification
            .poll("eng-1")
            .await
            .unwrap()
            .contains("running->stopped")
    );
    assert_eq!(notification.transitions.lock().unwrap().last.len(), 1);
    assert!(
        requests
            .lock()
            .unwrap()
            .iter()
            .any(|line| { line.starts_with("POST /v1/profiles/ad/start?engagement=eng+1 ") })
    );
    assert!(
        requests
            .lock()
            .unwrap()
            .iter()
            .any(|line| line.starts_with("POST /v1/profiles/ad/stop "))
    );
    assert!(
        requests
            .lock()
            .unwrap()
            .iter()
            .any(|line| line.starts_with("POST /v1/engagements/eng%201/cleanup "))
    );
    let graph = build_agent_with_ops(
        AgentBuild {
            model: Arc::new(GenericFakeChatModel::new([
                messages::ai(
                    "",
                    None,
                    &[messages::ToolCall::new(
                        "ops_start",
                        json!({"workload":"ad"}),
                        "ops-1",
                    )],
                ),
                messages::ai("ready", None, &[]),
                messages::ai("ready", None, &[]),
                messages::ai("ready", None, &[]),
                messages::ai("ready", None, &[]),
            ])),
            role: "decepticon".into(),
            system_prompt: "Coordinate".into(),
            backend: Arc::new(StateBackend),
            subagents: vec![],
            tools: tools(client),
            model_info: ModelInfo::default(),
            step_budget: None,
            budget: None,
            sandbox_notification: None,
            model_override: None,
            run_controls: None,
        },
        Some(notification),
    )
    .unwrap();
    let mut events = Vec::new();
    let graph = Arc::new(graph);
    let saver = Saver::memory();
    let error = invoke(
        &graph,
        &saver,
        "ops-tool-thread",
        Input::Value(json!({"messages":[messages::human("Start AD tools.", None)]})),
        &RunOpts {
            context: Some(json!({"engagement_name":"eng-1","workflow_id":"red-team"})),
            recursion_limit: 80,
            ..Default::default()
        },
        &mut |event| events.push(event),
    )
    .await
    .expect_err("ops_start is search work");
    assert!(crate::search::runtime::unfinished_close::is_premature(
        &error
    ));
    assert!(
        requests
            .lock()
            .unwrap()
            .iter()
            .any(|line| line.starts_with("POST /v1/profiles/ad/start?engagement=eng-1 "))
    );
    daemon.abort();
}

#[test]
fn optional_socket_is_missing_only_when_implicit_and_absent() {
    let root = tempfile::tempdir().unwrap();
    let missing = root.path().join("missing.sock");
    assert!(OpsClient::attach(missing.clone(), false).unwrap().is_none());
    assert!(OpsClient::attach(missing, true).is_err());
    assert!(
        OpsClient::attach(PathBuf::new(), true)
            .err()
            .unwrap()
            .contains("path is empty")
    );

    let stale = root.path().join("stale.sock");
    let listener = std::os::unix::net::UnixListener::bind(&stale).unwrap();
    drop(listener);
    assert!(
        OpsClient::attach(stale.clone(), false)
            .err()
            .unwrap()
            .contains(&stale.display().to_string())
    );

    let target = root.path().join("absent-target.sock");
    let dangling = root.path().join("dangling.sock");
    std::os::unix::fs::symlink(target, &dangling).unwrap();
    assert!(OpsClient::attach(dangling, false).is_err());

    let live = root.path().join("live.sock");
    let _listener = std::os::unix::net::UnixListener::bind(&live).unwrap();
    assert!(OpsClient::attach(live, false).unwrap().is_some());
}

#[test]
fn workload_path_cannot_escape_its_catalog_segment() {
    assert!(workload(&serde_json::from_value(json!({"workload":"../health"})).unwrap()).is_err());
    assert!(workload(&serde_json::from_value(json!({"workload":"-ad"})).unwrap()).is_err());
    assert!(workload(&serde_json::from_value(json!({"workload":"c2-havoc"})).unwrap()).is_ok());
    assert_eq!(
        engagement(Some(&json!({"configurable":{"engagement_name":"current"}}))).as_deref(),
        Some("current")
    );
    assert_eq!(
        engagement(Some(&json!({"engagement_name":"direct"}))).as_deref(),
        Some("direct")
    );
}

struct CapturingModel(Arc<Mutex<Vec<Value>>>);

impl ChatModel for CapturingModel {
    fn invoke(&self, request: ModelRequest) -> BoxFut<Result<Value, Fail>> {
        let seen = self.0.clone();
        Box::pin(async move {
            seen.lock()
                .expect("capture lock")
                .push(json!(request.messages));
            Ok(messages::ai("ready", None, &[]))
        })
    }
}

async fn read_http_request(stream: &mut tokio::net::UnixStream) -> Vec<u8> {
    let mut request = Vec::new();
    let mut buffer = [0; 4096];
    loop {
        let size = stream.read(&mut buffer).await.unwrap();
        if size == 0 {
            break;
        }
        request.extend_from_slice(&buffer[..size]);
        if request.windows(4).any(|part| part == b"\r\n\r\n") {
            break;
        }
    }
    request
}

async fn write_json_response(stream: &mut tokio::net::UnixStream, body: &Value) {
    let body = body.to_string();
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    stream.write_all(response.as_bytes()).await.unwrap();
}

fn reminder_in_model_input(seen: &Mutex<Vec<Value>>) -> bool {
    seen.lock()
        .unwrap()
        .iter()
        .any(|messages| messages.to_string().contains("<system-reminder>"))
}

async fn invoke_notification_turn(
    notification: Arc<OpsNotificationMiddleware>,
    seen: Arc<Mutex<Vec<Value>>>,
    thread: &str,
) {
    let graph = create_quantum_agent(
        Arc::new(CapturingModel(seen)),
        AgentOpts {
            middleware: vec![notification],
            ..Default::default()
        },
    )
    .unwrap();
    invoke(
        &Arc::new(graph),
        &Saver::memory(),
        thread,
        Input::Value(json!({"messages":[messages::human("status", None)]})),
        &RunOpts {
            context: Some(json!({"engagement_name":"eng-1"})),
            recursion_limit: 20,
            ..Default::default()
        },
        &mut |_| {},
    )
    .await
    .expect("notification turn");
}

#[tokio::test]
async fn before_model_injects_reminder_after_profiles_200() {
    let root = tempfile::tempdir().unwrap();
    let socket = root.path().join("ops.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let daemon = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let request = read_http_request(&mut stream).await;
            if request.is_empty() {
                continue;
            }
            write_json_response(
                &mut stream,
                &json!([{"workload":"ad","state":"running","engagement_id":"eng-1","since":"now"}]),
            )
            .await;
        }
    });

    let seen = Arc::new(Mutex::new(Vec::new()));
    let notification = Arc::new(OpsNotificationMiddleware::new(Arc::new(
        OpsClient::new(socket).unwrap(),
    )));
    let started = Instant::now();
    invoke_notification_turn(notification, seen.clone(), "ops-before-model-200").await;
    let elapsed = started.elapsed();
    daemon.abort();

    assert!(
        reminder_in_model_input(&seen),
        "model input: {:?}",
        seen.lock().unwrap()
    );
    assert!(
        elapsed < Duration::from_secs(2),
        "completed GET /v1/profiles 200 should not stall the turn, elapsed={elapsed:?}"
    );
}

#[tokio::test]
async fn before_model_times_out_hung_profiles_poll_and_later_delivers() {
    assert_eq!(OPS_POLL_TIMEOUT, Duration::from_secs(5));

    let root = tempfile::tempdir().unwrap();
    let socket = root.path().join("ops.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let respond = Arc::new(AtomicBool::new(false));
    let respond_flag = respond.clone();
    let daemon = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let respond_flag = respond_flag.clone();
            tokio::spawn(async move {
                let request = read_http_request(&mut stream).await;
                if request.is_empty() {
                    return;
                }
                if !respond_flag.load(Ordering::SeqCst) {
                    tokio::time::sleep(Duration::from_secs(30)).await;
                    return;
                }
                write_json_response(
                    &mut stream,
                    &json!([{"workload":"ad","state":"running","engagement_id":"eng-1","since":"now"}]),
                )
                .await;
            });
        }
    });

    let mut middleware = OpsNotificationMiddleware::new(Arc::new(OpsClient::new(socket).unwrap()));
    middleware.poll_timeout = Duration::from_millis(200);
    let notification = Arc::new(middleware);

    let hung_seen = Arc::new(Mutex::new(Vec::new()));
    let started = Instant::now();
    invoke_notification_turn(
        notification.clone(),
        hung_seen.clone(),
        "ops-before-model-hung",
    )
    .await;
    let hung_elapsed = started.elapsed();
    assert!(
        hung_elapsed < Duration::from_secs(2),
        "hung poll must leave before_model before the 30s client timeout, elapsed={hung_elapsed:?}"
    );
    assert!(
        !reminder_in_model_input(&hung_seen),
        "timed-out poll must skip the reminder, model input: {:?}",
        hung_seen.lock().unwrap()
    );

    respond.store(true, Ordering::SeqCst);
    let ready_seen = Arc::new(Mutex::new(Vec::new()));
    invoke_notification_turn(
        notification,
        ready_seen.clone(),
        "ops-before-model-after-timeout",
    )
    .await;
    daemon.abort();
    assert!(
        reminder_in_model_input(&ready_seen),
        "later successful poll must still emit the reminder, model input: {:?}",
        ready_seen.lock().unwrap()
    );
}

#[tokio::test]
#[ignore = "requires a live Decepticon launcher daemon on DECEPTICON_OPSCONTROL_SOCK"]
async fn live_launcher_daemon_read_only() {
    let client = OpsClient::from_env().unwrap().expect("OpsControl socket");
    let health = client.health().await.unwrap();
    assert_eq!(health["ok"], true);
    assert!(health["allowlist"].as_array().is_some());
    client.profiles().await.unwrap();
}
