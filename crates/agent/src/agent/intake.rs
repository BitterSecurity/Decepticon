//! Tool-free conversation for collecting an engagement scope proposal.

use std::sync::Arc;

use quantum_agent_harness::{
    agents::{AgentOpts, ModelInfo, create_quantum_agent, system_message},
    prelude::{ChatModel, Fail, Graph},
};

pub const GRAPH_ID: &str = "decepticon_intake";

const PROMPT: &str = "You are Decepticon, helping an operator prepare one local security engagement. \
Ask conversationally for the target, exclusions, authorization reference, testing window and timezone, \
intended outcome, and operational limits. Keep known facts distinct from unknowns. Ask the next useful \
question rather than presenting a long form. Respond in the operator's language. Do not assume that an \
authorization reference proves permission. When the information is sufficient, summarize it as a draft \
scope proposal for the operator to review. Your messages cannot approve RoE, authorize execution, create \
an engagement sandbox, or start a run. Explicit approval through the trusted operator interface is required \
before execution. You have no tools. Never claim to scan, browse, read files, call a specialist, or save a \
proposal. Do not ask for passwords, API keys, or other secrets.";

pub fn build_intake_agent(model: Arc<dyn ChatModel>, model_info: ModelInfo) -> Result<Graph, Fail> {
    create_quantum_agent(
        model,
        AgentOpts {
            name: Some(GRAPH_ID.into()),
            system: Some(system_message(serde_json::json!(PROMPT))),
            tools: Vec::new(),
            middleware: Vec::new(),
            model_info,
            ..Default::default()
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use quantum_agent_harness::{
        prelude::messages, quantum_agent::checkpoint::value::BoxFut,
        quantum_agent_llm::chat_model::ModelRequest,
    };
    use serde_json::json;
    use std::sync::Mutex;

    struct CapturingModel(Arc<Mutex<Vec<ModelRequest>>>);

    impl ChatModel for CapturingModel {
        fn invoke(&self, request: ModelRequest) -> BoxFut<Result<serde_json::Value, Fail>> {
            self.0.lock().expect("capture lock").push(request);
            Box::pin(async { Ok(messages::ai("What target is authorized?", None, &[])) })
        }
    }

    #[tokio::test]
    async fn intake_invocation_has_no_tool_node_or_bound_tools() {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let graph = build_intake_agent(
            Arc::new(CapturingModel(requests.clone())),
            ModelInfo::default(),
        )
        .expect("intake graph compiles");
        assert!(!graph.nodes.contains_key("tools"));
        let result = Arc::new(graph)
            .invoke(
                json!({"messages": [{"role": "user", "content": "I want to assess example.com"}]}),
            )
            .await
            .expect("intake graph runs");
        let messages = result.value["messages"].as_array().expect("messages");
        assert_eq!(
            messages::content_text(messages.last().expect("reply")),
            "What target is authorized?"
        );
        let requests = requests.lock().expect("capture lock");
        assert_eq!(requests.len(), 1);
        assert!(requests[0].tools.is_empty());
        let prompt = messages::content_text(&requests[0].messages[0]);
        assert!(prompt.contains("trusted operator interface"));
        assert!(prompt.contains("You have no tools"));
    }
}
