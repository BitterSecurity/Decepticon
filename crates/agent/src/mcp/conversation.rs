use serde_json::{Value, json};

const MAX_TEXT: usize = 2000;

pub(crate) fn build_transcript(
    state: &Value,
    thread_id: &str,
    run_status: &str,
    after_index: usize,
    limit: usize,
) -> Value {
    let messages = messages(state);
    let total = messages.len();
    let start = after_index;
    let window: Vec<Value> = messages
        .iter()
        .skip(start)
        .take(limit)
        .enumerate()
        .map(|(offset, raw)| to_message(start + offset, raw))
        .collect();
    json!({
        "thread_id": thread_id,
        "run_status": run_status,
        "total": total,
        "next_index": start + window.len(),
        "messages": window,
    })
}

pub(crate) fn build_engagement_state(state: &Value, thread_id: &str, run_status: &str) -> Value {
    let values = state.get("values").cloned().unwrap_or(json!({}));
    let name = values.get("engagement_name").and_then(Value::as_str);
    let mut context = serde_json::Map::new();
    if let Some(object) = values.as_object() {
        for (key, value) in object {
            if key != "messages" {
                context.insert(key.clone(), compact_value(value));
            }
        }
    }
    json!({
        "thread_id": thread_id,
        "engagement_name": name,
        "run_status": run_status,
        "message_count": messages(state).len(),
        "values": context,
    })
}

fn messages(state: &Value) -> Vec<Value> {
    state
        .get("values")
        .and_then(|values| values.get("messages"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(Value::is_object)
        .collect()
}

fn to_message(index: usize, raw: &Value) -> Value {
    let msg_type = raw.get("type").and_then(Value::as_str).unwrap_or("ai");
    let role = match msg_type {
        "human" => "user",
        "ai" => "assistant",
        other => other,
    };
    let tool_calls = raw
        .get("tool_calls")
        .and_then(Value::as_array)
        .map(|calls| {
            calls
                .iter()
                .filter(|call| call.is_object())
                .map(tool_call_label)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    json!({
        "index": index,
        "role": role,
        "text": truncate(&content_text(raw.get("content").unwrap_or(&Value::Null)), MAX_TEXT),
        "tool_calls": tool_calls,
        "name": raw.get("name").and_then(Value::as_str),
    })
}

fn content_text(content: &Value) -> String {
    if let Some(text) = content.as_str() {
        return text.to_owned();
    }
    if let Some(blocks) = content.as_array() {
        return blocks
            .iter()
            .filter_map(|block| {
                if let Some(text) = block.as_str() {
                    Some(text.to_owned())
                } else if block.get("type").and_then(Value::as_str) == Some("text") {
                    block.get("text").and_then(Value::as_str).map(str::to_owned)
                } else {
                    None
                }
            })
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
    }
    String::new()
}

fn tool_call_label(call: &Value) -> String {
    let name = call.get("name").and_then(Value::as_str).unwrap_or("tool");
    if name == "task"
        && let Some(args) = call.get("args")
        && let Some(target) = args
            .get("subagent_type")
            .or_else(|| args.get("subagent"))
            .or_else(|| args.get("description"))
            .and_then(Value::as_str)
    {
        return format!("task({})", truncate(target, 60));
    }
    name.to_owned()
}

fn truncate(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        text.to_owned()
    } else {
        format!("{}… (+{} chars)", &text[..limit], text.len() - limit)
    }
}

fn compact_value(value: &Value) -> Value {
    let encoded = value.to_string();
    if encoded.len() <= MAX_TEXT {
        value.clone()
    } else {
        json!(format!("<{} chars omitted>", encoded.len()))
    }
}
