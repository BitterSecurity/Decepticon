//! Synthesize ids for tool calls that arrive without one.
//!
//! OpenAI-compatible gateways can omit a streamed tool-call `id`, so the
//! assembled AI message keeps `id: null` or `""`. Tool execution pairs a
//! result with that id, and a missing value becomes `""`. This middleware
//! fills the `patch-tool-calls` slot: it assigns `call_` plus 24 hex chars
//! on the fresh model response and on resumed history, then runs the
//! harness dangling-call patcher.

use std::sync::Arc;

use quantum_agent_harness::agents::messages::msg_list;
use quantum_agent_harness::agents::{Fut, HookOut, Middleware, ModelCall, ModelResult, Next};
use quantum_agent_harness::middleware::PatchToolCallsMiddleware;
use quantum_agent_harness::prelude::{Fail, NodeCtx, messages};
use quantum_agent_harness::quantum_agent::graph::message::REMOVE_ALL_MESSAGES;
use serde_json::{Map, Value, json};

pub struct ToolCallIdSanitizingMiddleware;

fn synthetic_tool_call_id() -> String {
    let hex = uuid::Uuid::new_v4().simple().to_string();
    format!("call_{}", &hex[..24])
}

fn has_usable_id(call: &Map<String, Value>) -> bool {
    call.get("id")
        .and_then(Value::as_str)
        .is_some_and(|id| !id.is_empty())
}

fn tool_call_id_missing(message: &Value) -> bool {
    message
        .get("tool_call_id")
        .and_then(Value::as_str)
        .is_none_or(str::is_empty)
}

/// Assign synthetic ids to `tool_calls` whose id is missing, null, or empty.
/// Existing non-empty ids stay. `invalid_tool_calls` are left untouched.
/// A following tool result that was stored with an empty `tool_call_id` is
/// rebound to the synthesized id so a completed pair stays paired on resume.
pub(crate) fn sanitize_tool_call_ids(messages: &mut [Value]) -> bool {
    let mut changed = false;
    let mut index = 0;
    while index < messages.len() {
        if !messages::is_ai(&messages[index]) {
            index += 1;
            continue;
        }
        let mut synthesized = Vec::new();
        if let Some(calls) = messages[index]
            .get_mut("tool_calls")
            .and_then(Value::as_array_mut)
        {
            for call in calls {
                let Some(object) = call.as_object_mut() else {
                    continue;
                };
                if has_usable_id(object) {
                    continue;
                }
                let id = synthetic_tool_call_id();
                object.insert("id".into(), json!(&id));
                synthesized.push(id);
                changed = true;
            }
        }
        if !synthesized.is_empty() {
            let mut next_synth = 0;
            let mut cursor = index + 1;
            while cursor < messages.len() && messages::is_tool(&messages[cursor]) {
                if tool_call_id_missing(&messages[cursor])
                    && next_synth < synthesized.len()
                    && let Some(object) = messages[cursor].as_object_mut()
                {
                    object.insert("tool_call_id".into(), json!(&synthesized[next_synth]));
                    next_synth += 1;
                    changed = true;
                }
                cursor += 1;
            }
        }
        index += 1;
    }
    changed
}

impl Middleware for ToolCallIdSanitizingMiddleware {
    fn name(&self) -> String {
        "ToolCallIdSanitizingMiddleware".into()
    }

    fn has_before_agent(&self) -> bool {
        true
    }

    fn before_agent<'a>(
        &'a self,
        state: &'a Map<String, Value>,
        ctx: &'a NodeCtx,
    ) -> Fut<'a, Result<HookOut, Fail>> {
        Box::pin(async move {
            let mut history = msg_list(state.get("messages"));
            if history.is_empty() {
                return PatchToolCallsMiddleware.before_agent(state, ctx).await;
            }
            let changed = sanitize_tool_call_ids(&mut history);
            let mut effective = state.clone();
            if changed {
                effective.insert("messages".into(), Value::Array(history.clone()));
            }
            let patched = PatchToolCallsMiddleware
                .before_agent(&effective, ctx)
                .await?;
            if patched.is_some() {
                return Ok(patched);
            }
            if changed {
                let mut rewritten = vec![messages::remove(REMOVE_ALL_MESSAGES)];
                rewritten.extend(history);
                return Ok(Some(vec![("messages".into(), Value::Array(rewritten))]));
            }
            Ok(None)
        })
    }

    fn has_wrap_model_call(&self) -> bool {
        true
    }

    fn wrap_model_call<'a>(
        &'a self,
        mut req: ModelCall,
        next: Next<'a>,
    ) -> Fut<'a, Result<ModelResult, Fail>> {
        Box::pin(async move {
            let mut request_messages = (*req.messages).clone();
            if sanitize_tool_call_ids(&mut request_messages) {
                req.messages = Arc::new(request_messages);
            }
            let mut result = next.run(req).await?;
            sanitize_tool_call_ids(&mut result.messages);
            Ok(result)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    use quantum_agent_harness::prelude::{
        ChatModel, GenericFakeChatModel, ModelInfo, StateBackend, ToolRef, tool_fn,
    };
    use quantum_agent_harness::quantum_agent::checkpoint::value::BoxFut;
    use quantum_agent_harness::quantum_agent_llm::chat_model::ModelRequest;
    use serde_json::json;

    use crate::agent::{AgentBuild, build_agent};

    struct CapturingHistoryModel(Arc<Mutex<Vec<Value>>>);

    impl ChatModel for CapturingHistoryModel {
        fn invoke(&self, request: ModelRequest) -> BoxFut<Result<Value, Fail>> {
            let seen = self.0.clone();
            Box::pin(async move {
                *seen.lock().expect("capture lock") = request.messages;
                Ok(messages::ai("done", None, &[]))
            })
        }
    }

    fn ai_with_calls(calls: Vec<Value>) -> Value {
        json!({
            "type": "ai",
            "content": "",
            "additional_kwargs": {},
            "response_metadata": {},
            "tool_calls": calls,
        })
    }

    fn call(name: &str, id: Value) -> Value {
        json!({"name": name, "args": {"text": "hi"}, "id": id, "type": "tool_call"})
    }

    fn synthesized(id: &str) -> bool {
        id.starts_with("call_") && id.len() == 29 && id[5..].chars().all(|c| c.is_ascii_hexdigit())
    }

    fn graph_with(
        model: Arc<dyn ChatModel>,
        tools: Vec<ToolRef>,
    ) -> quantum_agent_harness::prelude::Graph {
        build_agent(AgentBuild {
            model,
            role: "blue_cell".into(),
            system_prompt: "Defensive role".into(),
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
        .expect("graph compiles")
    }

    fn echo_tool(seen: Arc<Mutex<Vec<String>>>) -> ToolRef {
        tool_fn(
            "echo",
            "Echo text.",
            json!({"type":"object","properties":{"text":{"type":"string"}}}),
            move |args, runtime| {
                let seen = seen.clone();
                async move {
                    seen.lock().expect("tool id").push(runtime.tool_call_id);
                    let text = args
                        .get("text")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_uppercase();
                    Ok::<_, Fail>(text)
                }
            },
        )
        .into_ref()
    }

    fn ai_messages(messages: &[Value]) -> Vec<&Value> {
        messages
            .iter()
            .filter(|message| messages::is_ai(message))
            .collect()
    }

    fn tool_messages(messages: &[Value]) -> Vec<&Value> {
        messages
            .iter()
            .filter(|message| messages::is_tool(message))
            .collect()
    }

    #[test]
    fn assigns_synthetic_id_to_null_and_empty_ids() {
        let mut messages = vec![ai_with_calls(vec![
            call("echo", Value::Null),
            call("echo", json!("")),
        ])];
        assert!(sanitize_tool_call_ids(&mut messages));
        let calls = messages[0]["tool_calls"].as_array().expect("calls");
        for item in calls {
            let id = item["id"].as_str().expect("synthesized id");
            assert!(synthesized(id), "{id}");
        }
        assert_ne!(calls[0]["id"], calls[1]["id"]);
    }

    #[test]
    fn preserves_existing_ids() {
        let mut messages = vec![ai_with_calls(vec![
            call("echo", json!("call_real")),
            call("echo", Value::Null),
        ])];
        assert!(sanitize_tool_call_ids(&mut messages));
        assert_eq!(messages[0]["tool_calls"][0]["id"], "call_real");
        let generated = messages[0]["tool_calls"][1]["id"]
            .as_str()
            .expect("generated");
        assert!(synthesized(generated), "{generated}");
    }

    #[test]
    fn leaves_complete_ids_and_invalid_calls_untouched() {
        let mut complete = vec![ai_with_calls(vec![call("echo", json!("call_1"))])];
        let before = complete.clone();
        assert!(!sanitize_tool_call_ids(&mut complete));
        assert_eq!(complete, before);

        let mut invalid = vec![json!({
            "type": "ai",
            "content": "",
            "tool_calls": [],
            "invalid_tool_calls": [{
                "name": "echo",
                "args": "{bad",
                "id": null,
                "error": "parse",
                "type": "invalid_tool_call"
            }],
        })];
        let before_invalid = invalid.clone();
        assert!(!sanitize_tool_call_ids(&mut invalid));
        assert_eq!(invalid, before_invalid);
    }

    #[test]
    fn non_ai_messages_pass_through() {
        let mut messages = vec![messages::human("hi", None)];
        let before = messages.clone();
        assert!(!sanitize_tool_call_ids(&mut messages));
        assert_eq!(messages, before);
    }

    #[tokio::test]
    async fn graph_pairs_idless_tool_call_with_synthesized_id() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let model = Arc::new(GenericFakeChatModel::new([
            ai_with_calls(vec![call("echo", Value::Null)]),
            messages::ai("done", None, &[]),
        ]));
        let graph = graph_with(model, vec![echo_tool(seen.clone())]);
        let result = Arc::new(graph)
            .invoke(json!({"messages": [{"role": "user", "content": "say hi"}]}))
            .await
            .expect("graph runs");
        let history = result.value["messages"].as_array().expect("messages");
        let ai = ai_messages(history)
            .into_iter()
            .find(|message| {
                message
                    .get("tool_calls")
                    .and_then(Value::as_array)
                    .is_some_and(|calls| !calls.is_empty())
            })
            .expect("tool-calling AI message");
        let synthesized_id = ai["tool_calls"][0]["id"].as_str().expect("AI tool call id");
        assert!(synthesized(synthesized_id), "{synthesized_id}");
        let tools = tool_messages(history);
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0]["tool_call_id"], synthesized_id);
        assert!(
            messages::content_text(tools[0]).contains("HI"),
            "{}",
            messages::content_text(tools[0])
        );
        assert_eq!(
            seen.lock().expect("tool id").as_slice(),
            [synthesized_id.to_string()]
        );
        assert_eq!(
            messages::content_text(history.last().expect("final")),
            "done"
        );
    }

    #[tokio::test]
    async fn graph_pairs_empty_string_id_with_synthesized_id() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let model = Arc::new(GenericFakeChatModel::new([
            ai_with_calls(vec![call("echo", json!(""))]),
            messages::ai("done", None, &[]),
        ]));
        let graph = graph_with(model, vec![echo_tool(seen.clone())]);
        let result = Arc::new(graph)
            .invoke(json!({"messages": [{"role": "user", "content": "say hi"}]}))
            .await
            .expect("graph runs");
        let history = result.value["messages"].as_array().expect("messages");
        let ai = ai_messages(history)
            .into_iter()
            .find(|message| {
                message
                    .get("tool_calls")
                    .and_then(Value::as_array)
                    .is_some_and(|calls| !calls.is_empty())
            })
            .expect("tool-calling AI message");
        let synthesized_id = ai["tool_calls"][0]["id"].as_str().expect("AI tool call id");
        assert!(synthesized(synthesized_id), "{synthesized_id}");
        let tools = tool_messages(history);
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0]["tool_call_id"], synthesized_id);
        assert_eq!(
            seen.lock().expect("tool id").as_slice(),
            [synthesized_id.to_string()]
        );
    }

    #[tokio::test]
    async fn graph_keeps_existing_id_and_pairs_parallel_idless_call() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let model = Arc::new(GenericFakeChatModel::new([
            ai_with_calls(vec![
                json!({"name": "echo", "args": {"text": "one"}, "id": "call_real", "type": "tool_call"}),
                json!({"name": "echo", "args": {"text": "two"}, "id": null, "type": "tool_call"}),
            ]),
            messages::ai("done", None, &[]),
        ]));
        let graph = graph_with(model, vec![echo_tool(seen.clone())]);
        let result = Arc::new(graph)
            .invoke(json!({"messages": [{"role": "user", "content": "say hi"}]}))
            .await
            .expect("graph runs");
        let history = result.value["messages"].as_array().expect("messages");
        let ai = ai_messages(history)
            .into_iter()
            .find(|message| {
                message
                    .get("tool_calls")
                    .and_then(Value::as_array)
                    .is_some_and(|calls| calls.len() == 2)
            })
            .expect("parallel AI message");
        assert_eq!(ai["tool_calls"][0]["id"], "call_real");
        let generated = ai["tool_calls"][1]["id"].as_str().expect("generated");
        assert!(synthesized(generated), "{generated}");
        let ids: Vec<_> = tool_messages(history)
            .iter()
            .map(|message| message["tool_call_id"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(ids, vec!["call_real".to_string(), generated.to_string()]);
        assert_eq!(
            seen.lock().expect("tool id").as_slice(),
            ["call_real", generated]
        );
    }

    #[tokio::test]
    async fn resumed_idless_dangling_call_is_synthesized_then_patched() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let graph = graph_with(Arc::new(CapturingHistoryModel(seen.clone())), vec![]);
        Arc::new(graph)
            .invoke(json!({"messages": [
                {"role": "user", "content": "continue"},
                ai_with_calls(vec![call("missing", Value::Null)])
            ]}))
            .await
            .expect("graph runs");
        let captured = seen.lock().expect("history");
        let ai = captured
            .iter()
            .find(|message| {
                messages::is_ai(message)
                    && message
                        .get("tool_calls")
                        .and_then(Value::as_array)
                        .is_some_and(|calls| !calls.is_empty())
            })
            .expect("history AI");
        let synthesized_id = ai["tool_calls"][0]["id"].as_str().expect("id");
        assert!(synthesized(synthesized_id), "{synthesized_id}");
        assert!(captured.iter().any(|message| {
            messages::is_tool(message)
                && message["tool_call_id"] == synthesized_id
                && messages::content_text(message).contains("did not complete")
        }));
    }

    #[tokio::test]
    async fn resumed_completed_empty_id_pair_keeps_result_paired() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let graph = graph_with(Arc::new(CapturingHistoryModel(seen.clone())), vec![]);
        Arc::new(graph)
            .invoke(json!({"messages": [
                {"role": "user", "content": "say hi"},
                {
                    "type": "ai",
                    "content": "",
                    "tool_calls": [{
                        "name": "echo",
                        "args": {"text": "hi"},
                        "id": null,
                        "type": "tool_call"
                    }]
                },
                {
                    "type": "tool",
                    "content": "HI",
                    "tool_call_id": "",
                    "name": "echo",
                    "status": "success"
                },
                {"role": "user", "content": "continue"}
            ]}))
            .await
            .expect("graph runs");
        let captured = seen.lock().expect("history");
        let ai = captured
            .iter()
            .find(|message| {
                messages::is_ai(message)
                    && message
                        .get("tool_calls")
                        .and_then(Value::as_array)
                        .is_some_and(|calls| !calls.is_empty())
            })
            .expect("history AI");
        let synthesized_id = ai["tool_calls"][0]["id"].as_str().expect("id");
        assert!(synthesized(synthesized_id), "{synthesized_id}");
        assert!(captured.iter().any(|message| {
            messages::is_tool(message)
                && message["tool_call_id"] == synthesized_id
                && messages::content_text(message).contains("HI")
        }));
        assert!(!captured.iter().any(|message| {
            messages::is_tool(message)
                && messages::content_text(message).contains("did not complete")
        }));
    }

    #[tokio::test]
    async fn dangling_valid_id_call_is_still_patched() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let graph = graph_with(Arc::new(CapturingHistoryModel(seen.clone())), vec![]);
        Arc::new(graph)
            .invoke(json!({"messages": [
                {"role": "user", "content": "continue"},
                messages::ai("", None, &[messages::ToolCall::new("missing", json!({}), "dangling-1")])
            ]}))
            .await
            .expect("graph runs");
        let captured = seen.lock().expect("history");
        assert!(captured.iter().any(|message| {
            messages::is_tool(message)
                && message["tool_call_id"] == "dangling-1"
                && messages::content_text(message).contains("did not complete")
        }));
    }
}
