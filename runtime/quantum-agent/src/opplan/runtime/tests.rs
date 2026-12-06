use super::*;
use quantum_agent_harness::agents::{AgentOpts, HookOut, create_quantum_agent};
use quantum_agent_harness::prelude::{ChatModel, messages};
use quantum_agent_harness::quantum_agent::checkpoint::value::BoxFut;
use quantum_agent_harness::quantum_agent::runtime::NodeCtx;
use quantum_agent_harness::quantum_agent_llm::chat_model::ModelRequest;
use serde_json::Map;
use std::sync::Mutex;

struct SeedObjective;

impl Middleware for SeedObjective {
    fn name(&self) -> String {
        "SeedObjective".into()
    }

    fn has_before_agent(&self) -> bool {
        true
    }

    fn before_agent<'a>(
        &'a self,
        _state: &'a Map<String, Value>,
        _ctx: &'a NodeCtx,
    ) -> Fut<'a, Result<HookOut, Fail>> {
        Box::pin(async {
            let cases: Value =
                serde_json::from_str(include_str!("../../../fixtures/opplan_model_cases.json"))
                    .unwrap();
            Ok(Some(vec![
                (
                    "objectives".into(),
                    json!([cases["objectives"][0]["expected"]]),
                ),
                ("engagement_name".into(), json!("demo")),
                ("threat_profile".into(), json!("apt-x")),
                ("plan_revision".into(), json!(7)),
            ]))
        })
    }
}

struct CapturingModel(Arc<Mutex<Vec<Value>>>);

impl ChatModel for CapturingModel {
    fn invoke(&self, request: ModelRequest) -> BoxFut<Result<Value, Fail>> {
        let seen = self.0.clone();
        Box::pin(async move {
            *seen.lock().unwrap() = request.messages;
            Ok(messages::ai("ready", None, &[]))
        })
    }
}

#[tokio::test]
async fn protected_plan_state_adds_live_status_to_model_turn() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let graph = create_quantum_agent(
        Arc::new(CapturingModel(seen.clone())),
        AgentOpts {
            middleware: vec![
                Arc::new(OpplanStateMiddleware::default()),
                Arc::new(SeedObjective),
            ],
            ..Default::default()
        },
    )
    .unwrap();
    for key in PROTECTED {
        assert!(
            !graph.input_keys.contains(&key.to_string()),
            "{key} is external input"
        );
    }
    Arc::new(graph).invoke(json!({"messages":[{"role":"user","content":"inspect"}],"plan_revision":999,"objectives":[{"id":"attacker"}]})).await.unwrap();
    let seen = seen.lock().unwrap();
    let system = messages::content_text(&seen[0]);
    assert!(system.contains("<OPPLAN_STATUS>"));
    assert!(system.contains("Engagement: demo"));
    assert!(system.contains("Status-ready candidates: OBJ-1"));
    assert!(system.contains("Plan revision: 7"));
    assert!(!system.contains("attacker"));
    assert!(!system.contains("999"));
}
