//! Graph values as the reference server serializes them: LangChain messages in their full
//! `model_dump` form, state snapshots as `ThreadState`, interrupts, task paths.

use quantum_agent::checkpoint::base::Saver;
use quantum_agent::errors::Fail;
use quantum_agent::types::{SnapshotTask, StateSnapshot, TaskState};
use serde_json::{Map, Value, json};

const MESSAGE_TYPES: [&str; 5] = ["human", "ai", "tool", "system", "chat"];

/// Whether `m` is a message dict (`{"type": "human"|…, "content": …}`).
fn is_message(m: &Map<String, Value>) -> bool {
    m.get("type").and_then(Value::as_str).is_some_and(|t| MESSAGE_TYPES.contains(&t)) && m.contains_key("content")
}

/// A message dict with LangChain's default fields (`BaseMessage.model_dump()` order).
fn full_message(m: &Map<String, Value>) -> Value {
    let typ = m["type"].as_str().unwrap_or_default();
    let mut out = Map::new();
    out.insert("content".into(), lc(m.get("content").cloned().unwrap_or(json!(""))));
    out.insert("additional_kwargs".into(), json!({}));
    out.insert("response_metadata".into(), json!({}));
    out.insert("type".into(), json!(typ));
    out.insert("name".into(), Value::Null);
    out.insert("id".into(), Value::Null);
    match typ {
        "ai" => {
            out.insert("tool_calls".into(), json!([]));
            out.insert("invalid_tool_calls".into(), json!([]));
            out.insert("usage_metadata".into(), Value::Null);
        }
        "tool" => {
            out.insert("tool_call_id".into(), Value::Null);
            out.insert("artifact".into(), Value::Null);
            out.insert("status".into(), json!("success"));
        }
        _ => {}
    }
    for (k, v) in m {
        if k != "content" {
            out.insert(k.clone(), lc(v.clone()));
        }
    }
    Value::Object(out)
}

/// Expand message dicts anywhere in a graph value (the JSON a Python server would produce
/// from message objects).
pub fn lc(v: Value) -> Value {
    match v {
        Value::Object(m) if is_message(&m) => full_message(&m),
        Value::Object(m) => Value::Object(m.into_iter().map(|(k, v)| (k, lc(v))).collect()),
        Value::Array(a) => Value::Array(a.into_iter().map(lc).collect()),
        v => v,
    }
}

/// Expand only message *objects* (dicts carrying `BaseMessage`'s `additional_kwargs` /
/// `response_metadata`, how the engine represents `AIMessage(...)` & co.) in what a node wrote:
/// the reference serializes the message objects of an `updates` event in full and plain dicts as
/// they were written (`add_messages` converts those for the state, not in the update).
pub fn lc_objects(v: Value) -> Value {
    match v {
        Value::Object(m) if is_message(&m) && m.contains_key("additional_kwargs") && m.contains_key("response_metadata") => full_message(&m),
        Value::Object(m) => Value::Object(m.into_iter().map(|(k, v)| (k, lc_objects(v))).collect()),
        Value::Array(a) => Value::Array(a.into_iter().map(lc_objects).collect()),
        v => v,
    }
}

/// An interrupt as threads/state report it: `{"id", "value"}`.
pub fn interrupt_json(v: &Value) -> Value {
    json!({"id": v.get("id").cloned().unwrap_or(Value::Null), "value": v.get("value").cloned().unwrap_or(Value::Null)})
}

/// An interrupt as run outputs and streams report it (`Interrupt` dataclass fields).
pub fn interrupt_output_json(v: &Value) -> Value {
    json!({"value": v.get("value").cloned().unwrap_or(Value::Null), "id": v.get("id").cloned().unwrap_or(Value::Null), "response_schema": null})
}

/// A task path (`"~__pregel_pull, node"`) as the JSON list Python's tuple becomes.
pub fn path_json(path: &str) -> Value {
    let p = path.strip_prefix('~').unwrap_or(path);
    Value::Array(
        p.split(", ")
            .map(|s| match s {
                "True" => json!(true),
                "False" => json!(false),
                s => s.parse::<i64>().map(|n| json!(n)).unwrap_or_else(|_| json!(s)),
            })
            .collect(),
    )
}

/// A checkpoint reference `{checkpoint_id, thread_id, checkpoint_ns[, checkpoint_map]}`.
pub fn ckpt_ref(thread_id: &str, ns: &str, id: &str, map: Option<&Map<String, Value>>) -> Value {
    let mut m = Map::new();
    m.insert("checkpoint_id".into(), json!(id));
    m.insert("thread_id".into(), json!(thread_id));
    m.insert("checkpoint_ns".into(), json!(ns));
    if let Some(map) = map {
        let mut cm = map.clone();
        cm.insert(ns.into(), json!(id));
        m.insert("checkpoint_map".into(), Value::Object(cm));
    }
    Value::Object(m)
}

/// Context for rendering one snapshot.
pub struct SnapCtx<'a> {
    pub saver: &'a Saver,
    pub thread_id: &'a str,
    /// Leave `checkpoint_ns` out of the root `checkpoint` (state requested by checkpoint id in
    /// the path: the reference echoes the config it was given).
    pub bare_checkpoint: bool,
}

/// A `StateSnapshot` as `ThreadState` JSON.
pub fn snapshot_json<'a>(
    cx: &'a SnapCtx<'a>,
    s: &'a StateSnapshot,
    ancestors: Option<&'a Map<String, Value>>,
) -> futures::future::BoxFuture<'a, Result<Value, Fail>> {
    Box::pin(async move {
        let ns = s.checkpoint_ns.as_str();
        let mut tasks = Vec::new();
        // ancestors of this snapshot's subgraphs: ours plus this checkpoint
        let mut child_map = ancestors.cloned().unwrap_or_default();
        if let Some(id) = &s.checkpoint_id {
            child_map.insert(ns.into(), json!(id));
        }
        for t in &s.tasks {
            tasks.push(task_json(cx, t, &child_map).await?);
        }
        let (created_at, metadata) = match &s.checkpoint_id {
            Some(id) => {
                // the snapshot carries its checkpoint's timestamp (upstream `StateSnapshot.created_at`);
                // reading the checkpoint again only for a snapshot without one
                let created = match &s.created_at {
                    Some(ts) => json!(ts),
                    None => cx.saver.get(cx.thread_id, ns, id).await?.map(|l| json!(l.ckpt.ts.text())).unwrap_or(Value::Null),
                };
                (created, s.metadata.clone().unwrap_or(Value::Null))
            }
            None => (Value::Null, Value::Null),
        };
        let checkpoint = s.checkpoint_id.as_deref().map(|id| {
            let mut r = ckpt_ref(cx.thread_id, ns, id, ancestors);
            if cx.bare_checkpoint && ancestors.is_none() {
                r.as_object_mut().unwrap().shift_remove("checkpoint_ns");
            }
            r
        });
        let parent = s.parent_checkpoint_id.as_deref().map(|id| ckpt_ref(cx.thread_id, ns, id, ancestors));
        let values = if s.checkpoint_id.is_some() || !s.values.is_empty() {
            lc(quantum_agent::stream::state_json(&s.values))
        } else {
            json!({})
        };
        Ok(json!({
            "values": values,
            "next": s.next,
            "tasks": tasks,
            "metadata": metadata,
            "created_at": created_at,
            "checkpoint": checkpoint,
            "parent_checkpoint": parent,
            "interrupts": s.interrupts.iter().map(|i| interrupt_json(i)).collect::<Vec<_>>(),
            "checkpoint_id": s.checkpoint_id,
            "parent_checkpoint_id": s.parent_checkpoint_id,
        }))
    })
}

async fn task_json(cx: &SnapCtx<'_>, t: &SnapshotTask, map: &Map<String, Value>) -> Result<Value, Fail> {
    let (checkpoint, state) = match &t.state {
        None => (Value::Null, Value::Null),
        Some(TaskState::Ns(ns)) => (json!({"thread_id": cx.thread_id, "checkpoint_ns": ns}), Value::Null),
        Some(TaskState::Snapshot(sub)) => (Value::Null, snapshot_json(cx, sub, Some(map)).await?),
    };
    Ok(json!({
        "id": t.id,
        "name": t.name,
        "path": path_json(&t.path),
        "error": t.error,
        "interrupts": t.interrupts.iter().map(|i| interrupt_json(i)).collect::<Vec<_>>(),
        "checkpoint": checkpoint,
        "state": state,
        "result": t.result.as_ref().map(|r| Value::Object(r.iter().cloned().collect())),
    }))
}

/// `{task_id: [interrupt, …]}` of a snapshot's tasks (the thread's `interrupts`).
pub fn thread_interrupts(s: &StateSnapshot) -> Value {
    let mut m = Map::new();
    for t in &s.tasks {
        if !t.interrupts.is_empty() {
            m.insert(t.id.clone(), Value::Array(t.interrupts.iter().map(|i| interrupt_json(i)).collect()));
        }
    }
    Value::Object(m)
}

/// Compact JSON as upstream's `json_dumpb` writes responses and stream events: `\u0000` in the
/// encoded text becomes `\ufffd`, so a NUL reads back as U+FFFD and the text `\u0000` as `\ufffd`.
pub fn dumps<T: serde::Serialize + ?Sized>(v: &T) -> String {
    let s = serde_json::to_string(v).unwrap_or_else(|_| "null".into());
    if s.contains("\\u0000") { s.replace("\\u0000", "\\ufffd") } else { s }
}

/// Compact JSON with sorted keys (how the reference's request validation prints instances).
pub fn sorted_compact(v: &Value) -> String {
    match v {
        Value::Object(m) => {
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort();
            let parts: Vec<String> = keys.iter().map(|k| format!("{}:{}", Value::String((*k).clone()), sorted_compact(&m[*k]))).collect();
            format!("{{{}}}", parts.join(","))
        }
        Value::Array(a) => format!("[{}]", a.iter().map(sorted_compact).collect::<Vec<_>>().join(",")),
        other => other.to_string(),
    }
}

/// A request validation error as the reference's JSON-schema validator words it.
pub fn schema_error(message: &str, keyword: &str, schema_path: &str, instance_path: &str, instance: &Value) -> String {
    format!("{message}\n\nFailed validating \"{keyword}\" in {schema_path}\n\nOn instance{instance_path}:\n    {}", sorted_compact(instance))
}
