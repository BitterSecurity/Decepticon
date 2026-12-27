use super::*;
use quantum_agent_harness::agents::{AgentOpts, create_quantum_agent};
use quantum_agent_harness::prelude::{Fail, GenericFakeChatModel, ModelInfo, tool_fn};
use std::fs;
use std::sync::Mutex;
use std::time::Duration;
use tokio::time::sleep;

const UNITS: &str = include_str!("../../fixtures/parity-units/internals_middleware.json");

/// Records the request and gives the answer that the case has.
struct Scripted {
    answer: Option<ApprovalDecision>,
    submitted: Mutex<Vec<Value>>,
}

impl ApprovalTransport for Scripted {
    fn submit(&self, request: &ApprovalRequest) -> std::io::Result<()> {
        self.submitted.lock().unwrap().push(request.to_json());
        Ok(())
    }

    fn wait_for_decision<'a>(
        &'a self,
        _request_id: &'a str,
        _timeout: Duration,
    ) -> futures::future::BoxFuture<'a, Option<ApprovalDecision>> {
        Box::pin(async { self.answer.clone() })
    }
}

fn rule(fields: &Value) -> ApprovalPolicyRule {
    let text = |key: &str| fields[key].as_str().map(str::to_owned);
    let default = ApprovalPolicyRule::default();
    ApprovalPolicyRule {
        technique_tag: text("technique_tag"),
        tool_pattern: text("tool_pattern"),
        timeout_seconds: fields["timeout_seconds"]
            .as_number()
            .map_or(default.timeout_seconds, Clone::clone),
        default_on_timeout: text("default_on_timeout").unwrap_or(default.default_on_timeout),
        reason: text("reason").unwrap_or_default(),
        audit_only: fields["audit_only"].as_bool().unwrap_or_default(),
    }
}

fn answer(fields: &Value) -> Option<ApprovalDecision> {
    let text = |key: &str| fields[key].as_str().unwrap_or_default().to_owned();
    fields.is_object().then(|| ApprovalDecision {
        request_id: String::new(),
        action: text("action"),
        operator_note: text("operator_note"),
        redirect_args: fields.get("redirect_args").cloned(),
    })
}

#[test]
fn verdicts_and_requests_match_recorded_python_calls() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    crate::research::recon_replay::each_unit(UNITS, "hitl", |args, expected| {
        let policy = match args[0].as_array() {
            Some(rules) => rules.iter().map(rule).collect(),
            None => default_high_impact_policy(),
        };
        let transport = Arc::new(Scripted {
            answer: answer(&args[3]),
            submitted: Mutex::default(),
        });
        let gate = HitlApprovalMiddleware::with_policy(
            policy,
            Some(transport.clone()),
            args[4].as_str().unwrap().into(),
            "recon".into(),
        )
        .unwrap()
        .gate;
        let (tool, call) = (args[1]["name"].as_str().unwrap(), &args[1]["args"]);
        let verdict = runtime.block_on(gate.judge(tool, call, &args[2]));
        let result = match verdict {
            Verdict::Run => json!({"ran": call}),
            Verdict::RunWith(args) => json!({"ran": args}),
            Verdict::Deny(note) => json!({"denied": denial_text(tool, &note)}),
        };
        let mut submitted = transport.submitted.lock().unwrap().clone();
        for request in &mut submitted {
            assert_eq!(request["request_id"].as_str().unwrap().len(), 36);
            assert!(request["created_at"].as_f64().unwrap() > 1e9);
            request["request_id"] = json!("<id>");
            request["created_at"] = json!("<time>");
        }
        // Compared as text, because the file has this key order and these numbers.
        let actual = json!({"result": result, "submitted": submitted}).to_string();
        assert_eq!(actual, expected.to_string());
    });
}

#[test]
fn a_pattern_that_cannot_be_compiled_is_refused() {
    let rule = ApprovalPolicyRule {
        tool_pattern: Some("deploy(".into()),
        ..ApprovalPolicyRule::default()
    };
    let gate = HitlApprovalMiddleware::with_policy(vec![rule], None, "e".into(), "a".into());
    let error = gate.err().unwrap();
    assert!(
        error.starts_with("invalid tool_pattern deploy(:"),
        "{error}"
    );
}

fn request(id: &str, audit_only: bool) -> ApprovalRequest {
    ApprovalRequest {
        request_id: id.into(),
        engagement_name: "eng".into(),
        agent_name: "recon".into(),
        tool_name: "c2_deploy".into(),
        tool_args_redacted: json!({}),
        matched_rule: ApprovalPolicyRule {
            audit_only,
            ..ApprovalPolicyRule::default()
        },
        reason: "r".into(),
        created_at: 1.0,
    }
}

#[tokio::test]
async fn in_process_decisions_reach_the_waiting_request() {
    let transport = InProcessApprovalTransport::default();
    transport.submit(&request("one", false)).unwrap();
    transport.submit(&request("audit", true)).unwrap();
    let pending: Vec<_> = transport
        .pending()
        .into_iter()
        .map(|r| r.request_id)
        .collect();
    assert_eq!(pending, ["one"]);
    let wait = Duration::from_secs(5);
    let operator = async {
        tokio::task::yield_now().await;
        for id in ["other", "one"] {
            transport.provide_decision(ApprovalDecision {
                request_id: id.into(),
                action: format!("allow {id}"),
                operator_note: String::new(),
                redirect_args: None,
            });
        }
    };
    let (decision, ()) = tokio::join!(transport.wait_for_decision("one", wait), operator);
    assert_eq!(decision.unwrap().action, "allow one");
    let consumed = transport.wait_for_decision("one", Duration::from_millis(1));
    assert_eq!(consumed.await, None);
    let kept = transport.wait_for_decision("other", wait).await;
    assert_eq!(kept.unwrap().action, "allow other");
}

#[test]
fn redaction_matches_the_cases_shared_with_python() {
    let cases: Vec<Value> =
        serde_json::from_str(include_str!("../../fixtures/hitl_redaction_cases.json")).unwrap();
    assert!(!cases.is_empty());
    for case in cases {
        assert_eq!(redact(&case["args"]), case["redacted"], "{}", case["name"]);
    }
    // Assembled here so the source holds no token-shaped literal.
    for token in [
        format!("{}{}", "AKIA", "A1".repeat(8)),
        format!("{}{}", "ghp_", "a1".repeat(18)),
        format!("{}{}", "sk-", "a1".repeat(12)),
    ] {
        assert_eq!(
            redaction::redact_text(&format!("echo {token} x")),
            "echo ***REDACTED*** x"
        );
    }
}

/// Asks an operator about `c2_deploy` for this many seconds.
fn deploy_gate(seconds: u64) -> HitlApprovalMiddleware {
    let rule = ApprovalPolicyRule {
        tool_pattern: Some("^c2_deploy$".into()),
        timeout_seconds: seconds.into(),
        reason: "operator approval".into(),
        ..ApprovalPolicyRule::default()
    };
    HitlApprovalMiddleware::with_policy(vec![rule], None, "eng".into(), "recon".into()).unwrap()
}

#[tokio::test]
async fn default_bash_rule_records_and_runs_without_waiting() {
    let workspace = tempfile::tempdir().expect("workspace");
    let tool = tool_fn(
        "bash",
        "Run a command for testing.",
        json!({"type":"object","properties":{"command":{"type":"string"}}}),
        |args, _| async move { Ok::<_, Fail>(format!("ran {}", args["command"])) },
    )
    .into_ref();
    let model = Arc::new(GenericFakeChatModel::new([
        messages::ai(
            "",
            None,
            &[messages::ToolCall::new(
                "bash",
                json!({"command":"mysql -pHunter2 -h db"}),
                "bash-1",
            )],
        ),
        messages::ai("done", None, &[]),
    ]));
    let graph = Arc::new(
        create_quantum_agent(
            model,
            AgentOpts {
                name: Some("recon".into()),
                tools: vec![tool],
                middleware: vec![
                    Arc::new(crate::engagement::EngagementContextMiddleware),
                    Arc::new(HitlApprovalMiddleware::new("recon".into())),
                ],
                model_info: ModelInfo::default(),
                ..Default::default()
            },
        )
        .expect("graph"),
    );
    let result = tokio::time::timeout(
        Duration::from_secs(20),
        graph.invoke(json!({
            "messages":[{"role":"user","content":"run"}],
            "workspace_path":workspace.path().to_str().unwrap()
        })),
    )
    .await
    .expect("an audit-only rule must not wait for a decision")
    .expect("run");
    let reply = result.value["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| messages::is_tool(item))
        .expect("tool reply");
    assert_eq!(
        messages::content_text(reply),
        "ran \"mysql -pHunter2 -h db\""
    );
    let records = fs::read_to_string(workspace.path().join("approvals/requests.jsonl")).unwrap();
    let record: Value = serde_json::from_str(records.trim()).expect("one record");
    assert_eq!(record["kind"], "approval_audit");
    assert_eq!(record["matched_rule"]["audit_only"], true);
    assert_eq!(
        record["tool_args_redacted"]["command"],
        "mysql -p***REDACTED*** -h db"
    );
}

#[tokio::test]
async fn file_transport_matches_request_id_and_skips_malformed_lines() {
    let temp = tempfile::tempdir().expect("workspace");
    let transport = FileBackedApprovalTransport::for_workspace(temp.path());
    transport.submit(&request("wanted", false)).expect("submit");
    assert!(transport.requests.exists());
    fs::write(&transport.decisions, "not JSON\n{\"kind\":\"approval_decision\",\"request_id\":\"other\",\"action\":\"allow\"}\n{\"kind\":\"approval_decision\",\"request_id\":\"wanted\",\"action\":\"redirect\",\"redirect_args\":{\"x\":1}}\n").expect("decisions");
    let decision = transport
        .wait_for_decision("wanted", Duration::from_millis(10))
        .await
        .expect("decision");
    assert_eq!(decision.action, "redirect");
    assert_eq!(decision.redirect_args, Some(json!({"x":1})));
}

#[tokio::test]
async fn graph_waits_for_operator_then_executes_redirected_args() {
    let workspace = tempfile::tempdir().expect("workspace");
    let workspace_path = workspace.path().to_str().expect("path").to_string();
    let seen = Arc::new(Mutex::new(Vec::<Value>::new()));
    let tool_seen = seen.clone();
    let tool = tool_fn(
        "c2_deploy",
        "Deploy for test.",
        json!({"type":"object","properties":{"target":{"type":"string"},"password":{"type":"string"}},"required":["target","password"]}),
        move |args, _| {
            let seen = tool_seen.clone();
            async move {
                seen.lock().expect("capture").push(Value::Object(args));
                Ok::<_, Fail>("executed")
            }
        },
    )
    .into_ref();
    let model = Arc::new(GenericFakeChatModel::new([
        messages::ai(
            "",
            None,
            &[messages::ToolCall::new(
                "c2_deploy",
                json!({"target":"old","password":"secret"}),
                "deploy-1",
            )],
        ),
        messages::ai("done", None, &[]),
    ]));
    let hitl = deploy_gate(2);
    let graph = Arc::new(
        create_quantum_agent(
            model,
            AgentOpts {
                name: Some("recon".into()),
                tools: vec![tool],
                middleware: vec![
                    Arc::new(crate::engagement::EngagementContextMiddleware),
                    Arc::new(hitl),
                ],
                model_info: ModelInfo::default(),
                ..Default::default()
            },
        )
        .expect("graph"),
    );
    let runner = async {
        graph.invoke(json!({"messages":[{"role":"user","content":"deploy"}],"workspace_path":workspace_path})).await.expect("run")
    };
    let operator = async {
        let transport = FileBackedApprovalTransport::for_workspace(workspace.path());
        let request = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if let Ok(data) = fs::read_to_string(&transport.requests)
                    && let Some(line) = data.lines().next()
                {
                    break serde_json::from_str::<Value>(line).expect("request JSON");
                }
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("approval request arrived");
        assert_eq!(request["tool_args_redacted"]["password"], "***REDACTED***");
        assert_eq!(request["agent_name"], "recon");
        assert_eq!(request["matched_rule"]["default_on_timeout"], "deny");
        fs::write(
            &transport.decisions,
            json!({
                "kind":"approval_decision",
                "request_id":request["request_id"],
                "action":"redirect",
                "redirect_args":{"target":"new","password":"secret"}
            })
            .to_string()
                + "\n",
        )
        .expect("decision");
    };
    let (result, ()) = tokio::join!(runner, operator);
    assert_eq!(
        seen.lock().expect("capture").as_slice(),
        &[json!({"target":"new","password":"secret"})]
    );
    let reply = result.value["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| messages::is_tool(item))
        .expect("tool reply");
    assert_eq!(messages::content_text(reply), "executed");
}

#[tokio::test]
async fn timeout_denies_high_impact_tool_without_execution() {
    let workspace = tempfile::tempdir().expect("workspace");
    let executed = Arc::new(Mutex::new(false));
    let executed_tool = executed.clone();
    let tool = tool_fn(
        "c2_deploy",
        "Deploy for test.",
        json!({"type":"object","properties":{}}),
        move |_, _| {
            let executed = executed_tool.clone();
            async move {
                *executed.lock().expect("capture") = true;
                Ok::<_, Fail>("should not execute")
            }
        },
    )
    .into_ref();
    let model = Arc::new(GenericFakeChatModel::new([
        messages::ai(
            "",
            None,
            &[messages::ToolCall::new("c2_deploy", json!({}), "deploy-1")],
        ),
        messages::ai("done", None, &[]),
    ]));
    let hitl = deploy_gate(0);
    let graph = Arc::new(
        create_quantum_agent(
            model,
            AgentOpts {
                name: Some("recon".into()),
                tools: vec![tool],
                middleware: vec![
                    Arc::new(crate::engagement::EngagementContextMiddleware),
                    Arc::new(hitl),
                ],
                model_info: ModelInfo::default(),
                ..Default::default()
            },
        )
        .expect("graph"),
    );
    let result = graph
        .invoke(json!({
            "messages":[{"role":"user","content":"deploy"}],
            "workspace_path":workspace.path().to_str().unwrap()
        }))
        .await
        .expect("run");
    assert!(!*executed.lock().expect("capture"));
    let reply = result.value["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| messages::is_tool(item))
        .expect("denial");
    assert_eq!(reply["status"], "error");
    assert!(messages::content_text(reply).contains("HITL gate denied"));
    assert!(messages::content_text(reply).contains("defaulting to ``deny``"));
}

#[tokio::test]
async fn failed_request_write_denies_even_a_default_allow_rule() {
    let temp = tempfile::tempdir().expect("root");
    let workspace_file = temp.path().join("occupied");
    fs::write(&workspace_file, "not a directory").expect("occupied path");
    let executed = Arc::new(Mutex::new(false));
    let executed_tool = executed.clone();
    let tool = tool_fn(
        "bash",
        "Run a command for testing.",
        json!({"type":"object","properties":{}}),
        move |_, _| {
            let executed = executed_tool.clone();
            async move {
                *executed.lock().expect("capture") = true;
                Ok::<_, Fail>("should not execute")
            }
        },
    )
    .into_ref();
    let model = Arc::new(GenericFakeChatModel::new([
        messages::ai(
            "",
            None,
            &[messages::ToolCall::new("bash", json!({}), "bash-1")],
        ),
        messages::ai("done", None, &[]),
    ]));
    let graph = Arc::new(
        create_quantum_agent(
            model,
            AgentOpts {
                name: Some("recon".into()),
                tools: vec![tool],
                middleware: vec![
                    Arc::new(crate::engagement::EngagementContextMiddleware),
                    Arc::new(HitlApprovalMiddleware::new("recon".into())),
                ],
                model_info: ModelInfo::default(),
                ..Default::default()
            },
        )
        .expect("graph"),
    );
    let result = graph
        .invoke(json!({
            "messages":[{"role":"user","content":"run"}],
            "workspace_path":workspace_file.to_str().unwrap()
        }))
        .await
        .expect("run");
    assert!(!*executed.lock().expect("capture"));
    let reply = result.value["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| messages::is_tool(item))
        .expect("denial");
    assert_eq!(reply["status"], "error");
    assert!(messages::content_text(reply).contains("approval request could not be submitted"));
}
