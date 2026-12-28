//! Message fields that the OpenAI message format does not have.

use quantum_agent_harness::prelude::Fail;
use quantum_agent_harness::quantum_agent_llm::openai::convert_message_to_dict;
use serde_json::{Map, Value, json};

use super::Family;
use crate::evidence::python_repr;
use crate::python_tool::truthy;

impl Family {
    /// The assistant message field that must be sent back.
    pub(super) fn kept_field(self) -> Option<&'static str> {
        match self {
            Self::DeepSeekThinking => Some("reasoning_content"),
            Self::ClaudeAdaptive => Some("thinking_blocks"),
            Self::Plain | Self::NvidiaNim => None,
        }
    }

    /// Copies the kept field of a provider message or delta into `message`.
    pub(super) fn keep(self, provider: &Value, message: &mut Value) {
        let Some(name) = self.kept_field() else {
            return;
        };
        let wanted = |value: &&Value| match self {
            Self::DeepSeekThinking => truthy(value),
            _ => !value.is_null(),
        };
        if let Some(value) = provider.get(name).filter(wanted) {
            message["additional_kwargs"][name] = value.clone();
        }
    }

    /// Body fields that replace the ones built from `messages`.
    pub(super) fn body_fields(self, messages: &[Value]) -> Result<Map<String, Value>, Fail> {
        let mut fields = Map::new();
        if self == Self::Plain {
            return Ok(fields);
        }
        let mut outbound = messages
            .iter()
            .map(|message| convert_message_to_dict(message, false).map(Value::Object))
            .collect::<Result<Vec<_>, _>>()?;
        match self {
            Self::DeepSeekThinking => {
                fields.insert("thinking".into(), json!({"type": "enabled"}));
                return_reasoning(messages, &mut outbound);
            }
            Self::ClaudeAdaptive => return_thinking(messages, &mut outbound),
            _ => outbound.iter_mut().for_each(flatten_content),
        }
        fields.insert("messages".into(), Value::Array(outbound));
        Ok(fields)
    }
}

fn is_assistant(message: &Value) -> bool {
    matches!(
        message.get("type").and_then(Value::as_str),
        Some("ai" | "AIMessageChunk")
    )
}

fn kept<'a>(message: &'a Value, name: &str) -> Option<&'a Value> {
    let kwargs = message.get("additional_kwargs")?.as_object()?;
    kwargs.get(name).filter(|_| is_assistant(message))
}

/// Python finds the source message by equal text, or takes the first one with
/// tool calls for every message that has some. So a later tool turn without
/// text gets the reasoning of an earlier one.
fn return_reasoning(messages: &[Value], outbound: &mut [Value]) {
    let content = |message: &Value| match message.get("content") {
        Some(value) if truthy(value) => text_or_empty(Some(value)),
        _ => String::new(),
    };
    let has_calls = |message: &Value| message.get("tool_calls").is_some_and(truthy);
    let sources: Vec<_> = messages
        .iter()
        .filter_map(|message| {
            let reasoning = kept(message, "reasoning_content").filter(|value| truthy(value))?;
            Some((content(message), has_calls(message), reasoning))
        })
        .collect();
    for message in outbound {
        if message["role"] != "assistant" || message.get("reasoning_content").is_some() {
            continue;
        }
        let (text, calls) = (content(message), has_calls(message));
        let source = sources
            .iter()
            .find(|(source, source_calls, _)| *source == text || (calls && *source_calls));
        if let Some((_, _, reasoning)) = source {
            message["reasoning_content"] = (*reasoning).clone();
        }
    }
}

fn return_thinking(messages: &[Value], outbound: &mut [Value]) {
    for (source, message) in messages.iter().zip(outbound) {
        if let Some(blocks) = kept(source, "thinking_blocks") {
            message["thinking_blocks"] = blocks.clone();
        }
    }
}

/// The text of one content part; `None` for an image or anything else.
fn part_text(part: &Value) -> Option<&str> {
    let map = match part {
        Value::String(text) => return Some(text),
        Value::Object(map) => map,
        _ => return None,
    };
    match map.get("type") {
        None | Some(Value::Null) => {}
        Some(Value::String(kind))
            if matches!(kind.as_str(), "text" | "input_text" | "output_text") => {}
        Some(_) => return None,
    }
    let text = given(map, "text").or_else(|| given(map, "content"));
    Some(text.and_then(Value::as_str).unwrap_or_default())
}

/// Joins text parts into one string. Content with other parts stays as it is,
/// for the provider to refuse.
fn flatten_content(message: &mut Value) {
    let Some(parts) = message.get("content").and_then(Value::as_array) else {
        return;
    };
    if let Some(texts) = parts.iter().map(part_text).collect::<Option<Vec<_>>>() {
        message["content"] = texts.concat().into();
    }
}

/// Python `map.get(key)`, when the value is truthy.
fn given<'a>(map: &'a Map<String, Value>, key: &str) -> Option<&'a Value> {
    map.get(key).filter(|value| truthy(value))
}

/// Python `str(value or "")`.
fn text_or_empty(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        Some(other) => python_repr(other),
        None => String::new(),
    }
}
