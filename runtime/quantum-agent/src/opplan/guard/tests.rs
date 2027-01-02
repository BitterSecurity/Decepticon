use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::agent::{AgentBuild, build_agent};
use quantum_agent_harness::prelude::{ChatModel, ModelInfo, StateBackend, ToolRef, tool_fn};
use quantum_agent_harness::quantum_agent::checkpoint::value::BoxFut;
use quantum_agent_harness::quantum_agent_llm::chat_model::ModelRequest;

struct CallingModel {
    first: Vec<messages::ToolCall>,
    calls: AtomicUsize,
}

impl ChatModel for CallingModel {
    fn invoke(&self, _request: ModelRequest) -> BoxFut<Result<Value, Fail>> {
        let first = self.first.clone();
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            Ok(if call == 0 {
                messages::ai("", None, &first)
            } else {
                messages::ai("done", None, &[])
            })
        })
    }
}

fn stub(name: &'static str, seen: Arc<Mutex<Vec<String>>>) -> ToolRef {
    tool_fn(
        name,
        "Record an invocation.",
        json!({"type":"object","properties":{}}),
        move |_, _| {
            let seen = seen.clone();
            async move {
                seen.lock().unwrap().push(name.into());
                Ok::<_, Fail>("ok")
            }
        },
    )
    .into_ref()
}

async fn run(calls: Vec<messages::ToolCall>, names: &[&'static str]) -> (Value, Vec<String>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let tools = names.iter().map(|name| stub(name, seen.clone())).collect();
    let graph = build_agent(AgentBuild {
        model: Arc::new(CallingModel {
            first: calls,
            calls: AtomicUsize::new(0),
        }),
        role: "decepticon".into(),
        system_prompt: "Coordinator".into(),
        backend: Arc::new(StateBackend),
        subagents: vec![],
        tools,
        model_info: ModelInfo::default(),
        step_budget: None,
        budget: None,
        sandbox_notification: None,
        model_override: None,
        run_controls: None,
    })
    .unwrap();
    let result = crate::search::runtime::unfinished_close::from_graph(
        graph,
        "opplan-guard",
        json!({"messages":[{"role":"user","content":"inspect"}]}),
    )
    .await;
    let invocations = seen.lock().unwrap().clone();
    (result, invocations)
}

fn rejected<'a>(state: &'a Value, id: &str) -> &'a Value {
    state["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| {
            messages::is_tool(message)
                && message.get("tool_call_id").and_then(Value::as_str) == Some(id)
        })
        .expect("tool result")
}

#[tokio::test]
async fn parallel_opplan_read_only_executes_the_first_call() {
    let (state, invoked) = run(
        vec![
            messages::ToolCall::new("list_objectives", json!({}), "list-1"),
            messages::ToolCall::new("get_objective", json!({}), "get-2"),
        ],
        &["list_objectives", "get_objective"],
    )
    .await;
    assert!(invoked.is_empty());
    assert!(
        messages::content_text(rejected(&state, "list-1")).contains("No objectives defined yet")
    );
    assert_eq!(rejected(&state, "get-2")["status"], "error");
    assert!(messages::content_text(rejected(&state, "get-2")).contains("parallel OPPLAN"));
}

#[tokio::test]
async fn workflow_selection_blocks_plan_and_task_in_same_model_step() {
    let (state, invoked) = run(
        vec![
            messages::ToolCall::new("select_workflow", json!({}), "select-1"),
            messages::ToolCall::new("commit_opplan", json!({}), "commit-2"),
            messages::ToolCall::new("task", json!({}), "task-3"),
        ],
        &["commit_opplan", "task"],
    )
    .await;
    assert!(invoked.is_empty());
    assert!(messages::content_text(rejected(&state, "commit-2")).contains("parallel OPPLAN"));
    assert!(messages::content_text(rejected(&state, "task-3")).contains("same model step"));
}

#[tokio::test]
async fn plan_mutation_blocks_task_in_same_model_step() {
    let (state, invoked) = run(
        vec![
            messages::ToolCall::new("commit_opplan", json!({}), "commit-1"),
            messages::ToolCall::new("task", json!({}), "task-2"),
        ],
        &["commit_opplan", "task"],
    )
    .await;
    assert!(invoked.is_empty());
    assert_eq!(rejected(&state, "commit-1")["status"], "error");
    assert_eq!(rejected(&state, "task-2")["status"], "error");
    assert!(messages::content_text(rejected(&state, "task-2")).contains("same model step"));
}
