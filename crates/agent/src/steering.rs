//! Operator guidance queued in `guidance/inbox.jsonl` for a running engagement.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;

use quantum_agent_harness::prelude::{Fail, ToolRef};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::evidence::{python_repr, python_repr_str};
use crate::python_tool::{
    UNBOUND, now_seconds, object, python_error, python_tool, strip, text_arg,
};
use crate::research::traces::python_ensure_ascii;

const KINDS: [&str; 6] = [
    "abort_objective",
    "credential",
    "exclude",
    "guidance",
    "hint",
    "reprioritize",
];
const PRIORITIES: [&str; 4] = ["critical", "high", "low", "normal"];

fn invalid(field: &str, value: &str, valid: &[&str]) -> Option<String> {
    (!valid.contains(&value)).then(|| {
        format!(
            "ERROR: invalid {field} {} — must be one of {}",
            python_repr_str(value),
            python_repr(&json!(valid))
        )
    })
}

/// Appends one ASCII-only line, so the Python reader's `splitlines()` cannot
/// break a record on a Unicode line separator.
fn append(path: &Path, record: &Value) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let line = python_ensure_ascii(&record.to_string()) + "\n";
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?
        .write_all(line.as_bytes())
}

fn send(workspace: &Path, args: &Map<String, Value>) -> String {
    let kind = text_arg(args, "kind", "guidance");
    let priority = text_arg(args, "priority", "normal");
    if let Some(error) =
        invalid("kind", kind, &KINDS).or_else(|| invalid("priority", priority, &PRIORITIES))
    {
        return error;
    }
    let id = Uuid::new_v4().simple().to_string()[..12].to_string();
    let message = json!({
        "id": id,
        "kind": kind,
        "text": text_arg(args, "text", ""),
        "priority": priority,
        "timestamp": now_seconds(),
    });
    match append(&workspace.join("guidance/inbox.jsonl"), &message) {
        Ok(()) => format!("Guidance queued (id={id}, kind={kind}, priority={priority})."),
        Err(error) => format!("ERROR: failed to write guidance — {error}"),
    }
}

fn display(message: &Map<String, Value>, key: &str, default: &str) -> String {
    match message.get(key) {
        None => default.into(),
        Some(Value::String(text)) => text.clone(),
        Some(other) => python_repr(other),
    }
}

fn pending(workspace: &Path) -> Result<String, Fail> {
    const NOTHING: &str = "No pending guidance messages.";
    let inbox = workspace.join("guidance/inbox.jsonl");
    if !inbox.exists() {
        return Ok(NOTHING.into());
    }
    let bytes = match fs::read(&inbox) {
        Ok(bytes) => bytes,
        Err(error) => return Ok(format!("ERROR: cannot read inbox — {error}")),
    };
    let raw = String::from_utf8(bytes)
        .map_err(|error| python_error("UnicodeDecodeError", error.to_string()))?;
    let messages: Vec<Value> = raw
        .lines()
        .filter_map(|line| serde_json::from_str(strip(line)).ok())
        .collect();
    if messages.is_empty() {
        return Ok(NOTHING.into());
    }
    let mut listing = format!("{} pending guidance message(s):\n", messages.len());
    for message in &messages {
        let message = object(message)?;
        listing.push_str(&format!(
            "\n  [{}] ({}/{}) {}",
            display(message, "id", "?"),
            display(message, "kind", "guidance"),
            display(message, "priority", "normal"),
            display(message, "text", ""),
        ));
    }
    Ok(listing)
}

fn acknowledge(workspace: &Path, args: &Map<String, Value>) -> String {
    let message_id = text_arg(args, "message_id", "");
    let record = json!({
        "type": "acknowledgment",
        "message_id": message_id,
        "action_taken": text_arg(args, "action_taken", ""),
        "acknowledged_at": now_seconds(),
    });
    match append(&workspace.join("guidance/archive.jsonl"), &record) {
        Ok(()) => format!("Acknowledged guidance {message_id}."),
        Err(error) => format!("ERROR: failed to write acknowledgment — {error}"),
    }
}

fn call(name: &str, workspace: Option<&Path>, args: &Map<String, Value>) -> Result<String, Fail> {
    let Some(workspace) = workspace else {
        return Ok(format!("ERROR: {UNBOUND}"));
    };
    match name {
        "send_operator_guidance" => Ok(send(workspace, args)),
        "list_operator_guidance" => pending(workspace),
        "acknowledge_guidance" => Ok(acknowledge(workspace, args)),
        _ => Err(python_error("ValueError", format!("unknown tool: {name}"))),
    }
}

pub fn tools() -> Vec<ToolRef> {
    vec![
        python_tool(
            "send_operator_guidance",
            "Write operator guidance to the inbox for the running engagement.\n\nWHEN TO USE: Called by the operator (via CLI /guide or web dashboard)\nto steer the agent mid-run without restarting.\n\nArgs:\n    text: The guidance message.\n    kind: One of: guidance, reprioritize, exclude, credential, hint, abort_objective\n    priority: One of: low, normal, high, critical",
            &[
                ("text", None),
                ("kind", Some(json!("guidance"))),
                ("priority", Some(json!("normal"))),
            ],
            call,
        ),
        python_tool(
            "list_operator_guidance",
            "List any pending operator guidance messages without consuming them.\n\nWHEN TO USE: To check if the operator has sent any guidance that has\nnot yet been consumed by the steering middleware.",
            &[],
            call,
        ),
        python_tool(
            "acknowledge_guidance",
            "Acknowledge that operator guidance has been received and acted upon.\n\nWHEN TO USE: After the agent has processed operator guidance, call this\nto record an acknowledgment so the operator can see the agent acted on it.\n\nArgs:\n    message_id: The id of the guidance message to acknowledge.\n    action_taken: Optional description of what the agent did in response.",
            &[("message_id", None), ("action_taken", Some(json!("")))],
            call,
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::python_tool::parity;

    #[test]
    fn guidance_tools_match_recorded_python_calls() {
        let tools = tools();
        parity::assert_specs_match(&tools);
        let names: Vec<_> = tools.iter().map(|tool| tool.name()).collect();
        parity::replay(&names, call);
    }

    #[tokio::test]
    async fn graph_calls_queue_then_list_guidance() {
        let workspace = tempfile::tempdir().unwrap();
        let text = "skip\u{2028}staging";
        let queued = parity::invoke_in_graph(
            tools(),
            "send_operator_guidance",
            json!({"text": text, "kind": "exclude"}),
            Some(workspace.path()),
        )
        .await;
        assert!(queued.contains("kind=exclude, priority=normal"), "{queued}");
        let inbox = fs::read_to_string(workspace.path().join("guidance/inbox.jsonl")).unwrap();
        assert!(inbox.is_ascii());
        let listed = pending(workspace.path()).unwrap();
        assert!(listed.starts_with("1 pending guidance message(s):"));
        assert!(listed.ends_with(&format!("(exclude/normal) {text}")));
        let unbound =
            parity::invoke_in_graph(tools(), "list_operator_guidance", json!({}), None).await;
        assert!(unbound.contains(UNBOUND), "{unbound}");
    }
}
