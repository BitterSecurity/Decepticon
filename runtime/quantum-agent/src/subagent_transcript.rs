//! Durable delegated-agent events, using the same payloads as the Python stream.

use std::sync::Arc;

use chrono::Utc;
use quantum_agent_harness::agents::{Fut, HookOut, Middleware};
use quantum_agent_harness::prelude::{CVal, Channel, Fail, StateKey, messages};
use quantum_agent_harness::quantum_agent::pycompat::py_repr;
use quantum_agent_harness::quantum_agent::runtime::NodeCtx;
use serde_json::{Map, Value, json};
use uuid::Uuid;

pub const STATE_KEY: &str = "subagent_transcripts";
const SESSION_KEY: &str = "_decepticon_subagent_session";
const START_KEY: &str = "_decepticon_subagent_started_at";
const SEEN_KEY: &str = "_decepticon_subagent_seen_messages";
const TRUNCATION_MARKER: &str = "…[truncated]";

fn transcript_channel() -> (String, StateKey) {
    (
        STATE_KEY.into(),
        Channel::BinOp {
            reducer: Arc::new(|current: &CVal, update: &CVal| {
                let mut entries = current.to_value().as_array().cloned().unwrap_or_default();
                if let Some(incoming) = update.to_value().as_array() {
                    entries.extend(incoming.iter().cloned());
                }
                Ok(CVal::json(json!(entries)))
            }),
            init: None,
        }
        .into(),
    )
}

/// The coordinator's reducer accepts several task() results in one graph step.
pub struct ParentTranscriptMiddleware;

impl Middleware for ParentTranscriptMiddleware {
    fn name(&self) -> String {
        "ParentTranscriptMiddleware".into()
    }

    fn channels(&self) -> Vec<(String, StateKey)> {
        vec![transcript_channel()]
    }
}

/// Records one delegated specialist invocation. All mutable data lives in graph
/// state so concurrent calls to the same specialist never share a session ID.
pub struct DelegatedTranscriptMiddleware {
    agent: String,
}

impl DelegatedTranscriptMiddleware {
    pub fn new(agent: String) -> Self {
        Self { agent }
    }

    fn base_event(&self, event_type: &str, session: &str) -> Map<String, Value> {
        let mut event = Map::new();
        event.insert("type".into(), json!(event_type));
        event.insert("created_at".into(), json!(Utc::now().to_rfc3339()));
        event.insert("agent".into(), json!(self.agent));
        event.insert("session_id".into(), json!(session));
        event
    }

    fn capture(&self, state: &Map<String, Value>, ctx: &NodeCtx, end: bool) -> HookOut {
        let session = state.get(SESSION_KEY)?.as_str()?;
        let all = state.get("messages").and_then(Value::as_array)?;
        let seen = state.get(SEEN_KEY).and_then(Value::as_u64).unwrap_or(0) as usize;
        let mut persisted = Vec::new();
        for message in all.iter().skip(seen) {
            if messages::is_ai(message) {
                let text = message_text(message)
                    .replace("<result>", "")
                    .replace("</result>", "")
                    .trim()
                    .to_owned();
                if !text.is_empty() {
                    let mut event = self.base_event("subagent_message", session);
                    event.insert("text".into(), json!(text));
                    emit(ctx, &mut persisted, Value::Object(event), false);
                }
                for call in messages::tool_calls(message) {
                    let mut event = self.base_event("subagent_tool_call", session);
                    event.insert("tool".into(), json!(call.name));
                    event.insert("args".into(), stream_args(&call.args));
                    event.insert("id".into(), json!(call.id));
                    emit(ctx, &mut persisted, Value::Object(event), false);
                }
            } else if messages::is_tool(message) {
                let id = message.get("tool_call_id").and_then(Value::as_str);
                let matched = all.iter().flat_map(messages::tool_calls).find(|call| {
                    call.id
                        .as_deref()
                        .is_some_and(|candidate| Some(candidate) == id)
                });
                let mut event = self.base_event("subagent_tool_result", session);
                event.insert(
                    "tool".into(),
                    json!(
                        matched
                            .as_ref()
                            .map_or("unknown", |call| call.name.as_str())
                    ),
                );
                event.insert(
                    "args".into(),
                    matched
                        .as_ref()
                        .map_or_else(|| json!({}), |call| stream_args(&call.args)),
                );
                event.insert("content".into(), json!(message_content(message)));
                event.insert(
                    "status".into(),
                    json!(
                        message
                            .get("status")
                            .and_then(Value::as_str)
                            .unwrap_or("success")
                    ),
                );
                event.insert("id".into(), json!(id));
                emit(ctx, &mut persisted, Value::Object(event), true);
            }
        }
        if end {
            let started = state
                .get(START_KEY)
                .and_then(Value::as_i64)
                .unwrap_or_else(|| Utc::now().timestamp_millis());
            let elapsed = (Utc::now().timestamp_millis() - started).max(0) as f64 / 1000.0;
            let mut event = self.base_event("subagent_end", session);
            event.insert("elapsed".into(), json!(elapsed));
            event.insert("cancelled".into(), json!(false));
            event.insert("error".into(), json!(false));
            emit(ctx, &mut persisted, Value::Object(event), false);
        }
        let mut update = vec![(SEEN_KEY.into(), json!(all.len()))];
        if !persisted.is_empty() {
            update.push((STATE_KEY.into(), json!(persisted)));
        }
        Some(update)
    }
}

impl Middleware for DelegatedTranscriptMiddleware {
    fn name(&self) -> String {
        "DelegatedTranscriptMiddleware".into()
    }

    fn channels(&self) -> Vec<(String, StateKey)> {
        vec![
            transcript_channel(),
            (SESSION_KEY.into(), Channel::LastValue.into()),
            (START_KEY.into(), Channel::LastValue.into()),
            (SEEN_KEY.into(), Channel::LastValue.into()),
        ]
    }

    fn private_keys(&self) -> Vec<String> {
        vec![SESSION_KEY.into(), START_KEY.into(), SEEN_KEY.into()]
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
            let session = Uuid::new_v4().simple().to_string()[..12].to_owned();
            let prompt = state
                .get("messages")
                .and_then(Value::as_array)
                .and_then(|all| {
                    all.iter()
                        .rev()
                        .find(|message| messages::msg_type(message) == "human")
                })
                .map(message_text)
                .unwrap_or_default();
            let mut event = self.base_event("subagent_start", &session);
            event.insert(
                "prompt".into(),
                json!(prompt.chars().take(200).collect::<String>()),
            );
            let event = Value::Object(event);
            ctx.write(event.clone());
            Ok(Some(vec![
                (SESSION_KEY.into(), json!(session)),
                (START_KEY.into(), json!(Utc::now().timestamp_millis())),
                (SEEN_KEY.into(), json!(0)),
                (STATE_KEY.into(), json!([event])),
            ]))
        })
    }

    fn has_before_model(&self) -> bool {
        true
    }
    fn before_model<'a>(
        &'a self,
        state: &'a Map<String, Value>,
        ctx: &'a NodeCtx,
    ) -> Fut<'a, Result<HookOut, Fail>> {
        Box::pin(async move { Ok(self.capture(state, ctx, false)) })
    }

    fn has_after_model(&self) -> bool {
        true
    }
    fn after_model<'a>(
        &'a self,
        state: &'a Map<String, Value>,
        ctx: &'a NodeCtx,
    ) -> Fut<'a, Result<HookOut, Fail>> {
        Box::pin(async move { Ok(self.capture(state, ctx, false)) })
    }

    fn has_after_agent(&self) -> bool {
        true
    }
    fn after_agent<'a>(
        &'a self,
        state: &'a Map<String, Value>,
        ctx: &'a NodeCtx,
    ) -> Fut<'a, Result<HookOut, Fail>> {
        Box::pin(async move { Ok(self.capture(state, ctx, true)) })
    }
}

fn message_text(message: &Value) -> String {
    match message.get("content") {
        Some(Value::Array(parts)) => parts
            .iter()
            .map(|part| {
                part.get("text")
                    .and_then(Value::as_str)
                    .or_else(|| part.as_str())
                    .unwrap_or("")
            })
            .collect::<Vec<_>>()
            .join(" ")
            .trim()
            .to_owned(),
        _ => messages::content_text(message),
    }
}

fn message_content(message: &Value) -> String {
    match message.get("content") {
        Some(Value::String(content)) => content.clone(),
        Some(other) => py_repr(other),
        None => String::new(),
    }
}

fn stream_args(args: &Value) -> Value {
    let Some(map) = args.as_object() else {
        return json!({});
    };
    Value::Object(
        map.iter()
            .map(|(key, value)| {
                let value = if value.is_object() || value.is_array() || value.is_null() {
                    json!(py_repr(value))
                } else {
                    value.clone()
                };
                (key.clone(), value)
            })
            .collect(),
    )
}

fn emit(ctx: &NodeCtx, persisted: &mut Vec<Value>, event: Value, tool_result: bool) {
    ctx.write(event.clone());
    if !tool_result {
        persisted.push(event);
        return;
    }
    let cap = std::env::var("DECEPTICON_SUBAGENT_TRANSCRIPT_RESULT_CAP")
        .ok()
        .and_then(|raw| raw.parse::<i64>().ok())
        .unwrap_or(8000);
    let mut copy = event;
    if cap > 0
        && let Some(content) = copy.get("content").and_then(Value::as_str)
    {
        let content_len = content.chars().count();
        if content_len > cap as usize {
            let shortened = format!(
                "{}{}",
                content.chars().take(cap as usize).collect::<String>(),
                TRUNCATION_MARKER
            );
            copy["content"] = json!(shortened);
        }
    }
    persisted.push(copy);
}
