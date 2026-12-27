//! Replays runs that were recorded from Python by
//! `packages/decepticon/tests/unit/skillogy/test_rust_skillogy_parity.py`.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::Request;
use axum::http::StatusCode;
use tokio::net::TcpListener;

use quantum_agent_harness::agents::{AgentOpts, create_quantum_agent};
use quantum_agent_harness::backends::StateBackend;
use quantum_agent_harness::prelude::{ChatModel, ModelInfo, messages};
use quantum_agent_harness::quantum_agent::checkpoint::value::BoxFut;
use quantum_agent_harness::quantum_agent_llm::chat_model::ModelRequest;

use super::*;
use crate::python_tool::parity;

fn fixture(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}

fn scope() -> SkillScope {
    let prefixes = ["/skills/standard/recon/", "/skills/shared/"];
    SkillScope::new(prefixes.map(str::to_owned).to_vec(), "recon").unwrap()
}

/// A loopback service that records each request and gives scripted replies.
async fn serve(replies: &Value) -> (SkillogyClient, Arc<Mutex<Vec<Value>>>) {
    let replies: VecDeque<Value> = replies.as_array().unwrap().clone().into();
    let (replies, seen) = (Arc::new(Mutex::new(replies)), Arc::default());
    let log: Arc<Mutex<Vec<Value>>> = Arc::clone(&seen);
    let app = Router::new().fallback(move |request: Request| {
        let (replies, log) = (replies.clone(), log.clone());
        async move {
            let path = request.uri().path().to_owned();
            let body = axum::body::to_bytes(request.into_body(), 1 << 20).await;
            let body: Value = serde_json::from_slice(&body.unwrap()).unwrap();
            log.lock()
                .unwrap()
                .push(json!({"path": path, "body": body}));
            let reply = replies.lock().unwrap().pop_front().unwrap();
            let status = StatusCode::from_u16(reply["status"].as_u64().unwrap() as u16);
            (status.unwrap(), reply["body"].as_str().unwrap().to_owned())
        }
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    (SkillogyClient::new(&url, None).unwrap(), seen)
}

#[tokio::test]
async fn load_skill_matches_recorded_python_calls() {
    let fixture = fixture(include_str!(
        "../../../fixtures/parity-units/skillogy_load_skill.json"
    ));
    let (client, _) = serve(&json!([])).await;
    parity::assert_specs_match(&fixture, &[load_skill_tool(client, scope())]);
    for case in fixture["cases"].as_array().unwrap() {
        let (client, seen) = serve(&case["replies"]).await;
        let args = json!({"name_or_path": case["target"]});
        let output = load(&client, &scope(), args.as_object().unwrap()).await;
        let actual = json!({"output": output.unwrap(), "requests": *seen.lock().unwrap()});
        assert_eq!(actual, case["expected"], "{}", case["name"]);
    }
}

#[test]
fn prompts_and_tools_match_recorded_python_roles() {
    let fixture = fixture(include_str!(
        "../../../fixtures/parity-units/skillogy_prompt.json"
    ));
    for case in fixture["cases"].as_array().unwrap() {
        let role = case["role"].as_str().unwrap();
        let sources = crate::skills::sources_for_role(role).unwrap();
        assert_eq!(json!(sources), case["sources"], "{role}");
        let middleware = SkillogyMiddleware::for_role(role).unwrap();
        let system = case["system"].as_str().filter(|text| !text.is_empty());
        let system = system.map(|text| system_message(json!(text)));
        let tools = middleware.tools();
        let names: Vec<_> = tools.iter().map(|tool| tool.name()).collect();
        let actual = json!({
            "tools": names,
            "system": with_prompt(system.as_ref(), &middleware.prompt)["content"],
        });
        assert_eq!(actual, case["expected"], "{role}");
    }
    assert!(SkillogyMiddleware::for_role("no-such-role").is_err());
}

#[test]
fn the_switch_matches_python_except_that_unset_means_off() {
    let fixture = fixture(include_str!(
        "../../../fixtures/parity-units/skillogy_switch.json"
    ));
    for case in fixture["cases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let actual = enabled(&|name| case["env"][name].as_str().map(str::to_owned));
        if matches!(name, "unset" | "blank") {
            assert!(!actual, "{name}");
            assert_eq!(case["expected"]["enabled"], true, "{name}");
        } else {
            assert_eq!(case["expected"]["enabled"], actual, "{name}");
        }
    }
}

#[test]
fn the_skills_slot_holds_the_selected_middleware() {
    let slot = |on| skills_slot(Arc::new(StateBackend) as BackendRef, "recon", on);
    assert_eq!(slot(true).unwrap().name(), "SkillogyMiddleware");
    assert_eq!(slot(false).unwrap().name(), "DecepticonSkillsMiddleware");
}

/// Calls `load_skill` once, then ends. Records the messages of each call.
struct LoadsOneSkill(Arc<Mutex<Vec<Vec<Value>>>>);

impl ChatModel for LoadsOneSkill {
    fn invoke(&self, request: ModelRequest) -> BoxFut<Result<Value, Fail>> {
        let mut calls = self.0.lock().unwrap();
        calls.push(request.messages);
        let first = calls.len() == 1;
        Box::pin(async move {
            let args = json!({"name_or_path": "/skills/shared/x/SKILL.md"});
            let call = messages::ToolCall::new("load_skill", args, "call-1");
            Ok(if first {
                messages::ai("", None, &[call])
            } else {
                messages::ai("done", None, &[])
            })
        })
    }
}

#[tokio::test]
async fn an_agent_reads_a_skill_through_the_service() {
    let body = r##"{"props": {"name": "x", "path": "/skills/shared/x/SKILL.md", "body": "# X"}}"##;
    let (client, seen) = serve(&json!([{"status": 200, "body": body}])).await;
    let calls = Arc::default();
    let options = AgentOpts {
        name: Some("recon".into()),
        system: Some(system_message(json!("Base system"))),
        middleware: vec![Arc::new(SkillogyMiddleware::new(client, scope(), "recon"))],
        model_info: ModelInfo::default(),
        ..Default::default()
    };
    let agent = create_quantum_agent(Arc::new(LoadsOneSkill(Arc::clone(&calls))), options);
    let input = json!({"messages": [messages::human("go", None)]});
    Arc::new(agent.unwrap()).invoke(input).await.unwrap();
    let calls = calls.lock().unwrap();
    let system = messages::content_text(&calls[0][0]);
    assert!(system.contains("Base system") && system.contains("[Skillogy quick reference]"));
    let reply = messages::content_text(calls[1].last().unwrap());
    assert_eq!(
        reply,
        "Base directory for this skill: /skills/shared/x\nSkill: x\n\n# X\n"
    );
    let scope = &seen.lock().unwrap()[0]["body"]["allowed_path_prefixes"];
    assert_eq!(
        *scope,
        json!(["/skills/standard/recon/", "/skills/shared/"])
    );
}
