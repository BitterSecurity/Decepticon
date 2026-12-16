use super::*;
use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use tokio::sync::Notify;

use crate::sandbox::client::SessionRequest;
use crate::sandbox::roe::{PolicyOptions, read_workspace_policy, sandbox_name};
use openshell_sdk::{ClientConfig, DeleteOptions, OpenShellClient};
use quantum_agent_harness::agents::{AgentOpts, create_quantum_agent};
use quantum_agent_harness::prelude::{GenericFakeChatModel, ModelInfo, messages};

const VECTOR: &str = "CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:H/I:H/A:H";

#[test]
fn work_verification_requires_explicit_private_root() {
    assert!(workspace(&json!({"workspace_path":"/workspace"}), true).is_ok());
    assert!(workspace(&json!({}), true).is_err());
    assert!(workspace(&json!({"workspace_path":"/workspace/other"}), true).is_err());
}

struct FakeSession {
    outputs: Mutex<VecDeque<Result<String, String>>>,
    calls: Mutex<Vec<(String, Value)>>,
    kill_error: Mutex<Option<String>>,
}

impl FakeSession {
    fn new(outputs: impl IntoIterator<Item = Result<&'static str, &'static str>>) -> Self {
        Self::new_owned(
            outputs
                .into_iter()
                .map(|result| result.map(str::to_owned).map_err(str::to_owned))
                .collect(),
        )
    }

    fn new_owned(outputs: Vec<Result<String, String>>) -> Self {
        Self {
            outputs: Mutex::new(outputs.into()),
            calls: Mutex::new(Vec::new()),
            kill_error: Mutex::new(None),
        }
    }
}

impl SessionRequest for FakeSession {
    fn request<'a>(
        &'a self,
        path: &'a str,
        body: Value,
        _timeout: f64,
    ) -> Fut<'a, Result<Value, String>> {
        self.calls.lock().expect("calls").push((path.into(), body));
        let result = match path {
            "/execute_tmux" => self
                .outputs
                .lock()
                .expect("outputs")
                .pop_front()
                .expect("expected command")
                .map(|output| json!({"output":output})),
            "/kill_session" => self
                .kill_error
                .lock()
                .expect("kill error")
                .clone()
                .map_or_else(|| Ok(json!({"ok":true})), Err),
            _ => panic!("unexpected sandbox route {path}"),
        };
        Box::pin(async move { result })
    }
}

fn args() -> Map<String, Value> {
    json!({
        "finding_id":"FIND-001",
        "poc_command":"positive",
        "success_patterns":"EXPLOITED",
        "negative_command":"baseline",
        "negative_patterns":"DENIED",
        "cvss_vector":VECTOR
    })
    .as_object()
    .expect("arguments")
    .clone()
}

async fn run(
    outputs: impl IntoIterator<Item = Result<&'static str, &'static str>>,
) -> (Value, Arc<FakeSession>) {
    let fake = Arc::new(FakeSession::new(outputs));
    let client = Arc::new(SandboxDaemonClient::with_request_transport(fake.clone()));
    let result = verify(
        client,
        "/workspace/eng",
        VerificationRequest::parse(&args()).expect("input"),
    )
    .await;
    (serde_json::to_value(result).expect("outcome"), fake)
}

#[tokio::test]
async fn validates_only_completed_positive_and_negative_control() {
    let (result, fake) = run([
        Ok("EXPLOITED\n[DCPTN_COMPLETE exit=0]"),
        Ok("DENIED\n[DCPTN_COMPLETE exit=0]"),
    ])
    .await;
    assert_eq!(result["validated"], true);
    assert_eq!(result["vuln_id"], "FIND-001");
    assert_eq!(result["success_signals"], json!(["EXPLOITED"]));
    assert_eq!(result["negative_signals"], json!(["DENIED"]));
    assert_eq!(result["cvss_score"], 9.8);
    assert_eq!(result["severity"], "critical");
    assert_eq!(result["exit_code"], 0);
    assert_eq!(result["negative_exit_code"], 0);
    let calls = fake.calls.lock().expect("calls");
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[0].0, "/execute_tmux");
    assert_eq!(calls[1].0, "/execute_tmux");
    assert_eq!(calls[2].0, "/kill_session");
    assert_eq!(calls[0].1["command"], "positive");
    assert_eq!(calls[1].1["command"], "baseline");
    assert_eq!(calls[0].1["workspace_path"], "/workspace/eng");
    assert_eq!(calls[1].1["workspace_path"], "/workspace/eng");
    assert_eq!(calls[2].1["workspace_path"], "/workspace/eng");
    assert_eq!(calls[2].1["session"], calls[0].1["session"]);
}

#[tokio::test]
async fn demotes_success_signal_present_in_baseline() {
    let (result, _) = run([
        Ok("EXPLOITED\n[DCPTN_COMPLETE exit=0]"),
        Ok("DENIED EXPLOITED\n[DCPTN_COMPLETE exit=0]"),
    ])
    .await;
    assert_eq!(result["validated"], false);
    assert_eq!(result["success_signals"], json!([]));
    assert_eq!(result["negative_signals"], json!(["DENIED"]));
}

#[tokio::test]
async fn incomplete_or_failed_control_cannot_validate() {
    let (incomplete, incomplete_session) = run([Ok("EXPLOITED")]).await;
    assert_eq!(incomplete["validated"], false);
    assert_eq!(incomplete["exit_code"], -1);
    assert_eq!(incomplete["negative_exit_code"], Value::Null);
    assert!(
        incomplete["summary"]
            .as_str()
            .unwrap()
            .contains("neg_ran=False")
    );
    assert!(
        incomplete["stderr_excerpt"]
            .as_str()
            .unwrap()
            .contains("POC_INCOMPLETE")
    );
    assert_eq!(
        incomplete_session.calls.lock().unwrap()[1].0,
        "/kill_session"
    );

    let (failed, _) = run([
        Ok("EXPLOITED\n[DCPTN_COMPLETE exit=0]"),
        Err("session lost"),
    ])
    .await;
    assert_eq!(failed["validated"], false);
    assert_eq!(failed["negative_exit_code"], -1);
    assert!(
        failed["negative_stderr_excerpt"]
            .as_str()
            .unwrap()
            .contains("SANDBOX_ERROR")
    );
}

#[tokio::test]
async fn graph_tool_returns_python_json_string() {
    let fake = Arc::new(FakeSession::new([
        Ok("EXPLOITED\n[DCPTN_COMPLETE exit=0]"),
        Ok("DENIED\n[DCPTN_COMPLETE exit=0]"),
    ]));
    let client = Arc::new(SandboxDaemonClient::with_request_transport(fake.clone()));
    let resolver: ClientResolver = Arc::new(move |_| {
        let client = client.clone();
        Box::pin(async move { Ok(client) })
    });
    let model = Arc::new(GenericFakeChatModel::new([
        messages::ai(
            "",
            None,
            &[messages::ToolCall::new(
                "validate_workspace_finding",
                Value::Object(args()),
                "tool-1",
            )],
        ),
        messages::ai("done", None, &[]),
    ]));
    let graph = create_quantum_agent(
        model,
        AgentOpts {
            name: Some("finding_verifier".into()),
            tools: vec![tool_with_resolver(resolver, false)],
            model_info: ModelInfo::default(),
            ..Default::default()
        },
    )
    .expect("graph");
    let state = Arc::new(graph)
        .invoke(json!({"messages":[{"role":"user","content":"check"}],"workspace_path":"/workspace/eng"}))
        .await
        .expect("invoke")
        .value;
    let tool_content = state["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .find(|message| messages::is_tool(message))
        .map(messages::content_text)
        .expect("tool response");
    let result: Value = serde_json::from_str(&tool_content).expect("JSON string response");
    assert_eq!(result["validated"], true);
    assert_eq!(fake.calls.lock().unwrap().len(), 3);
}

#[test]
fn rejects_non_base_cvss_and_selects_only_python_verifier_roles() {
    let mut missing = args();
    missing.remove("poc_command");
    let error = VerificationRequest::parse(&missing).expect_err("mandatory command");
    assert_eq!(error["error"], "mandatory verification fields are missing");
    assert!(
        error["fields"]
            .as_array()
            .unwrap()
            .contains(&json!("poc_command"))
    );
    let mut input = args();
    input.insert(
        "cvss_vector".into(),
        json!("CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:H/I:H/A:H/E:F"),
    );
    assert!(VerificationRequest::parse(&input).is_err());
    for vector in [
        "CVSS:3.1/AV:n/AC:L/PR:N/UI:N/S:U/C:H/I:H/A:H",
        "CVSS:3.1/AV:N/AC:l/PR:N/UI:N/S:U/C:H/I:H/A:H",
        "CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:H/I:H/A:h",
    ] {
        input.insert("cvss_vector".into(), json!(vector));
        assert!(VerificationRequest::parse(&input).is_err(), "{vector}");
    }
    assert!(crate::roles::has_workspace_verification("verifier"));
    assert!(crate::roles::has_workspace_verification("finding_verifier"));
    assert!(!crate::roles::has_workspace_verification("recon"));
}

#[tokio::test]
async fn python_lookahead_signal_matches_without_literal_fallback() {
    let mut input = args();
    input.insert("success_patterns".into(), json!("EXPLOITED(?=\\s+token)"));
    let fake = Arc::new(FakeSession::new([
        Ok("EXPLOITED token\n[DCPTN_COMPLETE exit=0]"),
        Ok("DENIED\n[DCPTN_COMPLETE exit=0]"),
    ]));
    let client = Arc::new(SandboxDaemonClient::with_request_transport(fake));
    let result = verify(
        client,
        "/workspace/eng",
        VerificationRequest::parse(&input).expect("input"),
    )
    .await;
    assert!(result.validated);
    assert_eq!(result.success_signals, ["EXPLOITED(?=\\s+token)"]);
}

#[tokio::test]
async fn invalid_regex_uses_python_literal_fallback() {
    let mut input = args();
    input.insert("success_patterns".into(), json!("[broken"));
    let fake = Arc::new(FakeSession::new([
        Ok("[broken\n[DCPTN_COMPLETE exit=0]"),
        Ok("DENIED\n[DCPTN_COMPLETE exit=0]"),
    ]));
    let client = Arc::new(SandboxDaemonClient::with_request_transport(fake));
    let result = verify(
        client,
        "/workspace/eng",
        VerificationRequest::parse(&input).expect("input"),
    )
    .await;
    assert!(result.validated);
    assert_eq!(result.success_signals, ["[broken"]);
}

#[tokio::test]
async fn baseline_regex_limit_cannot_promote_a_finding() {
    let mut input = args();
    input.insert(
        "success_patterns".into(),
        json!("EXPLOITED,^(a|b|ab)*(?>c)"),
    );
    let baseline = format!("{}\nDENIED\n[DCPTN_COMPLETE exit=0]", "ab".repeat(30));
    let fake = Arc::new(FakeSession::new_owned(vec![
        Ok("EXPLOITED\n[DCPTN_COMPLETE exit=0]".into()),
        Ok(baseline),
    ]));
    let client = Arc::new(SandboxDaemonClient::with_request_transport(fake.clone()));
    let result = verify(
        client,
        "/workspace/eng",
        VerificationRequest::parse(&input).expect("input"),
    )
    .await;
    assert!(!result.validated);
    assert!(
        result
            .error
            .unwrap_or_default()
            .contains("signal pattern evaluation failed")
    );
    assert_eq!(fake.calls.lock().unwrap()[2].0, "/kill_session");
}

#[tokio::test]
async fn cleanup_failure_is_reported_and_cannot_validate() {
    let fake = Arc::new(FakeSession::new([
        Ok("EXPLOITED\n[DCPTN_COMPLETE exit=0]"),
        Ok("DENIED\n[DCPTN_COMPLETE exit=0]"),
    ]));
    *fake.kill_error.lock().unwrap() = Some("daemon lost session".into());
    let client = Arc::new(SandboxDaemonClient::with_request_transport(fake.clone()));
    let result = verify(
        client,
        "/workspace/eng",
        VerificationRequest::parse(&args()).expect("input"),
    )
    .await;
    assert!(!result.validated);
    assert!(
        result
            .error
            .unwrap_or_default()
            .contains("sandbox session cleanup failed")
    );
    assert_eq!(result.success_signals, ["EXPLOITED"]);
    assert_eq!(fake.calls.lock().unwrap()[2].0, "/kill_session");
}

struct BlockingSession {
    block_at: usize,
    executed: AtomicUsize,
    entered: Notify,
    release: Notify,
    killed: Notify,
    calls: Mutex<Vec<(String, Value)>>,
}

impl BlockingSession {
    fn new(block_at: usize) -> Self {
        Self {
            block_at,
            executed: AtomicUsize::new(0),
            entered: Notify::new(),
            release: Notify::new(),
            killed: Notify::new(),
            calls: Mutex::new(Vec::new()),
        }
    }
}

impl SessionRequest for BlockingSession {
    fn request<'a>(
        &'a self,
        path: &'a str,
        body: Value,
        _timeout: f64,
    ) -> Fut<'a, Result<Value, String>> {
        self.calls.lock().unwrap().push((path.into(), body));
        Box::pin(async move {
            match path {
                "/execute_tmux" => {
                    let index = self.executed.fetch_add(1, Ordering::SeqCst);
                    if index == self.block_at {
                        self.entered.notify_one();
                        self.release.notified().await;
                    }
                    let output = if index == 0 {
                        "EXPLOITED\n[DCPTN_COMPLETE exit=0]"
                    } else {
                        "DENIED\n[DCPTN_COMPLETE exit=0]"
                    };
                    Ok(json!({"output":output}))
                }
                "/kill_session" => {
                    self.killed.notify_one();
                    Ok(json!({"ok":true}))
                }
                _ => panic!("unexpected route {path}"),
            }
        })
    }
}

async fn assert_cancel_kills_session(block_at: usize) {
    let fake = Arc::new(BlockingSession::new(block_at));
    let client = Arc::new(SandboxDaemonClient::with_request_transport(fake.clone()));
    let request = VerificationRequest::parse(&args()).expect("input");
    let task = tokio::spawn(verify(client, "/workspace/eng", request));
    tokio::time::timeout(std::time::Duration::from_secs(2), fake.entered.notified())
        .await
        .expect("command entered sandbox");
    task.abort();
    assert!(task.await.expect_err("canceled verify").is_cancelled());
    tokio::time::timeout(std::time::Duration::from_secs(2), fake.killed.notified())
        .await
        .expect("sandbox session terminated after cancellation");
    let calls = fake.calls.lock().unwrap();
    assert_eq!(calls.len(), block_at + 2);
    assert_eq!(calls.last().unwrap().0, "/kill_session");
    assert_eq!(calls.last().unwrap().1["workspace_path"], "/workspace/eng");
    assert_eq!(calls.last().unwrap().1["session"], calls[0].1["session"]);
}

#[tokio::test]
async fn canceling_positive_command_kills_its_session_without_running_baseline() {
    assert_cancel_kills_session(0).await;
}

#[tokio::test]
async fn canceling_negative_command_kills_the_same_session() {
    assert_cancel_kills_session(1).await;
}

/// Opt in with a running OpenShell gateway and a Decepticon sandbox image:
/// DECEPTICON_OPENSHELL_ENDPOINT=http://127.0.0.1:8080 \
/// DECEPTICON_OPENSHELL_IMAGE=decepticon-sandbox:current-source \
/// cargo test --lib live_openshell_workspace_verifier -- --ignored
///
/// The host fixture is temporary, so this tests admission and the private
/// verifier path. The full admitted_tool host /workspace mapping requires a
/// separate run inside the Decepticon container.
#[tokio::test]
#[ignore = "requires an OpenShell gateway and a Decepticon sandbox image"]
async fn live_openshell_workspace_verifier() {
    use std::collections::HashMap;
    use std::time::Duration;

    let endpoint = std::env::var("DECEPTICON_OPENSHELL_ENDPOINT")
        .expect("set DECEPTICON_OPENSHELL_ENDPOINT for the live OpenShell test");
    let image = std::env::var("DECEPTICON_OPENSHELL_IMAGE")
        .expect("set DECEPTICON_OPENSHELL_IMAGE for the live OpenShell test");
    let gateway = if endpoint.contains("://") {
        endpoint
    } else {
        format!("http://{endpoint}")
    };
    let client = OpenShellClient::connect(ClientConfig::new(gateway))
        .await
        .expect("connect to OpenShell gateway");
    let fixture = tempfile::tempdir().expect("unique host workspace");
    std::fs::create_dir(fixture.path().join("plan")).expect("plan directory");
    std::fs::write(
        fixture.path().join("plan/roe.json"),
        br#"{"machine_enforcement":{"in_scope":["192.0.2.1/32"]}}"#,
    )
    .expect("approved TEST-NET RoE");
    let path = fixture.path().to_str().expect("UTF-8 host workspace");
    let options = PolicyOptions::from_values(&HashMap::from([(
        "DECEPTICON_OSINT_EGRESS_HOSTS".into(),
        String::new(),
    )]))
    .expect("local policy options");
    let policy = read_workspace_policy(path, &options).expect("approved RoE");
    let name = sandbox_name(path, &policy.compiled.canonical_hash, &policy.approval_hash)
        .expect("unique sandbox name");
    let scoped = client.workspace("default");

    // Keep assertions after cleanup so provisioning or verifier failures do
    // not leave this fixture's sandbox behind.
    let request = VerificationRequest::parse(
        &json!({
            "finding_id":"LIVE-TEST-NET",
            "poc_command":"printf EXPLOITED",
            "success_patterns":"EXPLOITED",
            "negative_command":"printf DENIED",
            "negative_patterns":"DENIED",
            "cvss_vector":VECTOR
        })
        .as_object()
        .expect("verification arguments")
        .clone(),
    )
    .expect("complete verification request");
    let result: Result<VerificationOutcome, String> = async {
        let resolver =
            LocalBindingResolver::new(client.clone(), "default".into(), Some(image), options)?;
        let binding = resolver.resolve(path).await?;
        Ok(verify(binding.daemon.clone(), "/workspace", request).await)
    }
    .await;

    let deletion = scoped
        .delete_sandbox(
            &name,
            DeleteOptions {
                allow_missing: true,
            },
        )
        .await
        .expect("delete only this test's sandbox");
    scoped
        .wait_deleted(
            &name,
            Duration::from_secs(120),
            deletion.sandbox_id.as_deref(),
        )
        .await
        .expect("wait for this test's sandbox deletion");

    let outcome = result.expect("live admitted verifier");
    assert!(outcome.validated, "live verification failed: {outcome:?}");
    assert_eq!(outcome.error, None, "session cleanup must succeed");
    assert_eq!(outcome.success_signals, ["EXPLOITED"]);
    assert_eq!(outcome.negative_signals, ["DENIED"]);
    assert_eq!(outcome.exit_code, 0);
    assert_eq!(outcome.negative_exit_code, Some(0));
    assert_ne!(outcome.output_hash, outcome.negative_output_hash);
    assert_eq!(outcome.cvss_score, 9.8);
}
