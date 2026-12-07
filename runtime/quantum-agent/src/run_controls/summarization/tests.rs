use super::*;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use quantum_agent_harness::prelude::*;
use quantum_agent_harness::quantum_agent::checkpoint::value::BoxFut;
use quantum_agent_harness::quantum_agent_llm::chat_model::ModelRequest;
use serde_json::json;

use crate::{
    agent::{AgentBuild, build_agent},
    run_controls::RunControlsMiddleware,
};

struct CountingModel(Arc<AtomicUsize>);

fn long_history() -> Vec<serde_json::Value> {
    let mut messages = Vec::new();
    for index in 0..12 {
        messages.push(json!({
            "role": if index % 2 == 0 { "user" } else { "assistant" },
            "content": format!("{index}: {}", "history ".repeat(100)),
        }));
    }
    messages.push(json!({"role": "user", "content": "continue"}));
    messages
}

impl ChatModel for CountingModel {
    fn invoke(&self, _request: ModelRequest) -> BoxFut<Result<serde_json::Value, Fail>> {
        let calls = self.0.clone();
        Box::pin(async move {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(messages::ai("done", None, &[]))
        })
    }
}

#[tokio::test]
async fn explicit_token_threshold_compacts_only_the_selected_run() {
    let calls = Arc::new(AtomicUsize::new(0));
    let graph = Arc::new(
        build_agent(AgentBuild {
            model: Arc::new(CountingModel(calls.clone())),
            role: "decepticon".into(),
            system_prompt: "Test coordinator".into(),
            backend: Arc::new(StateBackend),
            subagents: vec![],
            tools: vec![],
            model_info: ModelInfo::default(),
            step_budget: None,
            budget: None,
            sandbox_notification: None,
            model_override: None,
            run_controls: Some(Arc::new(RunControlsMiddleware::openai(
                "decepticon".into(),
                OpenAiConfig::new("http://127.0.0.1:1/v1", "unused"),
            ))),
        })
        .expect("graph"),
    );
    graph
        .invoke(json!({"messages": long_history()}))
        .await
        .expect("default turn");
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    graph
        .invoke(json!({"messages": long_history(), "run_controls": {"autocompact": 1024}}))
        .await
        .expect("compacted turn");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        3,
        "summary and response model calls"
    );
}
