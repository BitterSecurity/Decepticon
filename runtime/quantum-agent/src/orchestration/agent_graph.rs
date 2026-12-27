//! The agent tree in `agents/graph.json` and the per-agent message inboxes.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use quantum_agent_harness::prelude::{Fail, ToolRef};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::python_call::Args;
use crate::python_json::dumps_ascii;
use crate::python_tool::{
    UNBOUND, error_json, item, list, now_seconds, object, pretty, python_error, python_tool, strip,
    truthy, type_name,
};
use crate::python_value::python_repr;
use crate::reporting::export::{decode_utf8, mkdir_p, os_error};
use crate::research::traces::python_ensure_ascii;

/// Python's recursion limit less the frames a tool call already uses. A tree
/// with a cycle reaches it.
const MAX_DEPTH: usize = 950;
const MAX_SKILLS: usize = 5;
const TASK_PREVIEW: usize = 100;

static GRAPH_LOCK: Mutex<()> = Mutex::new(());

fn type_error(message: impl Into<String>) -> Fail {
    python_error("TypeError", message)
}

fn inbox_path(workspace: &Path, agent_id: &str) -> PathBuf {
    workspace.join("agents").join(agent_id).join("inbox.jsonl")
}

fn load(workspace: &Path) -> Value {
    fs::read_to_string(workspace.join("agents/graph.json"))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_else(|| json!({"agents": {}, "root": null}))
}

fn save(workspace: &Path, data: &Value) -> Result<(), Fail> {
    let path = workspace.join("agents/graph.json");
    mkdir_p(&workspace.join("agents"))?;
    let staged = path.with_extension("tmp");
    fs::write(&staged, python_ensure_ascii(&pretty(data)))
        .map_err(|error| os_error(&staged, error))?;
    fs::rename(&staged, &path).map_err(|error| os_error(&path, error))?;
    Ok(())
}

fn append(path: &Path, record: &Value) -> Result<(), Fail> {
    if let Some(parent) = path.parent() {
        mkdir_p(parent)?;
    }
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .and_then(|mut file| file.write_all((dumps_ascii(record) + "\n").as_bytes()))
        .map_err(|error| os_error(path, error))?;
    Ok(())
}

fn message_id() -> String {
    Uuid::new_v4().simple().to_string()[..8].into()
}

/// Python `data["agents"]`.
fn agents(data: &Value) -> Result<&Value, Fail> {
    match data {
        Value::Object(map) => item(map, "agents"),
        other => Err(type_error(format!(
            "'{}' object has no key 'agents'",
            type_name(other)
        ))),
    }
}

/// Python `id in container`.
fn contains(container: &Value, id: &Value) -> Result<bool, Fail> {
    match (container, id) {
        (Value::Object(_), Value::Array(_) | Value::Object(_)) => Err(unhashable(id)),
        (Value::Object(map), id) => Ok(id.as_str().is_some_and(|id| map.contains_key(id))),
        (Value::Array(items), id) => Ok(items.contains(id)),
        (Value::String(text), Value::String(id)) => Ok(text.contains(id.as_str())),
        (other, _) => Err(type_error(format!(
            "argument of type '{}' is not iterable",
            type_name(other)
        ))),
    }
}

fn unhashable(value: &Value) -> Fail {
    type_error(format!("unhashable type: '{}'", type_name(value)))
}

/// Python `data["agents"][id]` for an id that `contains` found.
fn agent_mut<'a>(data: &'a mut Value, id: &str) -> Result<&'a mut Value, Fail> {
    data.get_mut("agents")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| type_error("agents is not a dict"))?
        .get_mut(id)
        .ok_or_else(|| python_error("KeyError", python_repr(&json!(id))))
}

/// Python `value[:count]`.
fn head(value: &Value, count: usize) -> Result<Value, Fail> {
    match value {
        Value::Array(items) => Ok(items.iter().take(count).cloned().collect()),
        Value::String(text) => Ok(json!(text.chars().take(count).collect::<String>())),
        Value::Object(_) => Err(python_error(
            "KeyError",
            format!("slice(None, {count}, None)"),
        )),
        other => Err(type_error(format!(
            "'{}' object is not subscriptable",
            type_name(other)
        ))),
    }
}

/// The items of Python `for item in value`; a missing value has none.
fn items(value: Option<&Value>) -> Result<Vec<Value>, Fail> {
    match value {
        Some(Value::String(text)) => Ok(text.chars().map(|ch| json!(ch.to_string())).collect()),
        Some(Value::Object(map)) => Ok(map.keys().map(|key| json!(key)).collect()),
        value => list(value).map(<[Value]>::to_vec),
    }
}

/// Python `json.loads(text) if text.strip() else []`, or `[]` when it is invalid.
fn json_or_empty(text: &str) -> Value {
    if strip(text).is_empty() {
        return json!([]);
    }
    serde_json::from_str(text).unwrap_or(json!([]))
}

fn or_empty(agent: &Map<String, Value>, key: &str) -> Value {
    agent.get(key).cloned().unwrap_or(json!(""))
}

fn register(workspace: &Path, args: &Args) -> Result<String, Fail> {
    let id = args.required("agent_id")?;
    let name = args.required("name")?;
    let task = args.required("task")?;
    let parent = args.text("parent_id", "")?;
    let skills = json_or_empty(args.text("skills_json", "[]")?);

    let mut data = load(workspace);
    if contains(agents(&data)?, &json!(id))? {
        return Ok(error_json(format!("agent {id} already registered")));
    }
    let record = json!({
        "id": id,
        "name": name,
        "task": task,
        "parent_id": if parent.is_empty() { Value::Null } else { json!(parent) },
        "skills": head(&skills, MAX_SKILLS)?,
        "status": "running",
        "registered_at": now_seconds(),
        "children": [],
    });
    data["agents"]
        .as_object_mut()
        .ok_or_else(|| type_error("agents is not a dict"))?
        .insert(id.into(), record);
    if !parent.is_empty() && contains(&data["agents"], &json!(parent))? {
        add_child(agent_mut(&mut data, parent)?, id)?;
    }
    if !truthy(item(object(&data)?, "root")?) {
        data["root"] = json!(id);
    }
    save(workspace, &data)?;
    mkdir_p(&workspace.join("agents").join(id))?;
    Ok(pretty(&json!({"registered": true, "agent_id": id})))
}

fn add_child(parent: &mut Value, id: &str) -> Result<(), Fail> {
    object(parent)?;
    if parent.get("children").is_none() {
        parent["children"] = json!([]);
    }
    match &mut parent["children"] {
        Value::Array(children) => children.push(json!(id)),
        other => {
            return Err(python_error(
                "AttributeError",
                format!("'{}' object has no attribute 'append'", type_name(other)),
            ));
        }
    }
    Ok(())
}

fn too_deep(depth: usize) -> Result<(), Fail> {
    if depth > MAX_DEPTH {
        return Err(python_error(
            "RecursionError",
            "maximum recursion depth exceeded",
        ));
    }
    Ok(())
}

/// One row per agent, each parent before its children.
fn branches(agents: &Map<String, Value>, root: &Value) -> Result<Vec<Value>, Fail> {
    let unknown = json!({});
    let mut tree = Vec::new();
    let mut waiting = vec![(root.clone(), 0)];
    while let Some((id, depth)) = waiting.pop() {
        too_deep(depth)?;
        let agent = object(lookup(agents, &id)?.unwrap_or(&unknown))?;
        tree.push(json!({
            "indent": "  ".repeat(depth),
            "id": id,
            "name": or_empty(agent, "name"),
            "status": agent.get("status").cloned().unwrap_or(json!("unknown")),
            "task_preview": head(&or_empty(agent, "task"), TASK_PREVIEW)?,
            "skills": agent.get("skills").cloned().unwrap_or(json!([])),
        }));
        let children = items(agent.get("children"))?;
        waiting.extend(children.into_iter().rev().map(|child| (child, depth + 1)));
    }
    Ok(tree)
}

/// Python `agents.get(id)`.
fn lookup<'a>(agents: &'a Map<String, Value>, id: &Value) -> Result<Option<&'a Value>, Fail> {
    match id {
        Value::Array(_) | Value::Object(_) => Err(unhashable(id)),
        id => Ok(id.as_str().and_then(|id| agents.get(id))),
    }
}

/// Counts values as a Python dict with `value` keys does, in JSON key form.
pub(crate) fn count_value(counts: &mut Map<String, Value>, value: &Value) -> Result<(), Fail> {
    let key = match value {
        Value::Array(_) | Value::Object(_) => return Err(unhashable(value)),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    };
    let count = counts.get(&key).and_then(Value::as_u64).unwrap_or(0);
    counts.insert(key, json!(count + 1));
    Ok(())
}

fn view(workspace: &Path) -> Result<String, Fail> {
    let data = load(workspace);
    let agents = match object(&data)?.get("agents") {
        Some(agents) if truthy(agents) => object(agents)?,
        _ => return Ok(pretty(&json!({"agents": [], "total": 0}))),
    };
    let tree = match data.get("root").filter(|root| truthy(root)) {
        Some(root) => branches(agents, root)?,
        None => Vec::new(),
    };
    let mut counts = Map::new();
    for agent in agents.values() {
        let status = object(agent)?.get("status");
        count_value(&mut counts, status.unwrap_or(&json!("unknown")))?;
    }
    Ok(pretty(
        &json!({"total": agents.len(), "status_counts": counts, "tree": tree}),
    ))
}

fn send(workspace: &Path, args: &Args) -> Result<String, Fail> {
    let target = args.required("target_agent_id")?;
    let message = args.required("message")?;
    let kind = args.text("message_type", "information")?;
    let priority = args.text("priority", "normal")?;
    let sender = args.text("sender_id", "")?;

    let mut data = load(workspace);
    let known = object(&data)?.get("agents").cloned().unwrap_or(json!({}));
    if !contains(&known, &json!(target))? {
        return Ok(error_json(format!("agent {target} not found")));
    }
    let agent = agent_mut(&mut data, target)?;
    if let Some(status @ ("completed" | "crashed" | "stopped")) =
        object(agent)?.get("status").and_then(Value::as_str)
    {
        return Ok(error_json(format!(
            "agent {target} is {status} — cannot receive messages"
        )));
    }
    let id = message_id();
    let record = json!({
        "id": id,
        "from": sender,
        "type": kind,
        "priority": priority,
        "message": message,
        "sent_at": now_seconds(),
    });
    append(&inbox_path(workspace, target), &record)?;
    Ok(pretty(
        &json!({"sent": true, "to": target, "message_id": id}),
    ))
}

fn post_report(workspace: &Path, parent: &str, id: &str, report: &Value) -> Result<(), Fail> {
    let record = json!({
        "id": message_id(),
        "from": id,
        "type": "completion_report",
        "priority": "high",
        "message": dumps_ascii(report),
        "sent_at": now_seconds(),
    });
    append(&inbox_path(workspace, parent), &record)
}

fn finish(workspace: &Path, args: &Args) -> Result<String, Fail> {
    let id = args.required("agent_id")?;
    let summary = args.required("result_summary")?;
    let findings = json_or_empty(args.text("findings_json", "[]")?);
    let open_items = json_or_empty(args.text("open_items_json", "[]")?);
    let success = args.boolean("success", true)?;
    let recommendations = args.text("recommendations", "")?;

    let mut data = load(workspace);
    if !contains(agents(&data)?, &json!(id))? {
        return Ok(error_json(format!("agent {id} not found")));
    }
    let agent = agent_mut(&mut data, id)?;
    let fields = agent
        .as_object_mut()
        .ok_or_else(|| type_error("agent does not support item assignment"))?;
    fields.insert("status".into(), json!("completed"));
    fields.insert("completed_at".into(), json!(now_seconds()));
    let report = json!({
        "agent_id": id,
        "agent_name": or_empty(fields, "name"),
        "success": success,
        "result_summary": summary,
        "findings_filed": findings,
        "open_items": open_items,
        "recommendations": recommendations,
        "completed_at": now_seconds(),
    });
    fields.insert("completion_report".into(), report.clone());
    let parent = fields.get("parent_id").cloned().unwrap_or_default();
    if truthy(&parent)
        && contains(&data["agents"], &parent)?
        && let Some(parent) = parent.as_str()
    {
        post_report(workspace, parent, id, &report)?;
    }
    save(workspace, &data)?;
    Ok(pretty(
        &json!({"finished": true, "agent_id": id, "report": report}),
    ))
}

enum Step {
    Visit(Value, usize),
    Stop(String),
}

/// Stops an agent after its children, so leaves come first. Gives the ids in
/// the order they stopped.
fn stop_tree(
    agents: &mut Map<String, Value>,
    root: &str,
    cascade: bool,
    reason: &str,
) -> Result<Vec<String>, Fail> {
    let mut stopped = Vec::new();
    let mut steps = vec![Step::Visit(json!(root), 0)];
    while let Some(step) = steps.pop() {
        let (id, depth) = match step {
            Step::Visit(id, depth) => (id, depth),
            Step::Stop(id) => {
                if let Some(agent) = agents.get_mut(&id) {
                    agent["status"] = json!("stopped");
                    agent["stopped_at"] = json!(now_seconds());
                    agent["stop_reason"] = json!(reason);
                }
                stopped.push(id);
                continue;
            }
        };
        too_deep(depth)?;
        let (Some(agent), Some(name)) = (lookup(agents, &id)?.filter(|a| truthy(a)), id.as_str())
        else {
            continue;
        };
        let agent = object(agent)?;
        let status = agent.get("status").and_then(Value::as_str);
        if matches!(status, Some("completed" | "stopped")) {
            continue;
        }
        steps.push(Step::Stop(name.into()));
        if cascade {
            let children = items(agent.get("children"))?.into_iter().rev();
            steps.extend(children.map(|child| Step::Visit(child, depth + 1)));
        }
    }
    Ok(stopped)
}

fn stop(workspace: &Path, args: &Args) -> Result<String, Fail> {
    let id = args.required("agent_id")?;
    let cascade = args.boolean("cascade", true)?;
    let reason = args.text("reason", "")?;
    let mut data = load(workspace);
    if !contains(agents(&data)?, &json!(id))? {
        return Ok(error_json(format!("agent {id} not found")));
    }
    let known = data["agents"]
        .as_object_mut()
        .ok_or_else(|| python_error("AttributeError", "agents object has no attribute 'get'"))?;
    let stopped = stop_tree(known, id, cascade, reason)?;
    save(workspace, &data)?;
    Ok(pretty(&json!({"stopped": stopped, "count": stopped.len()})))
}

/// Characters where Python's `str.splitlines()` ends a line. `\r\n` leaves an
/// empty line, which the reader skips.
fn is_line_break(ch: char) -> bool {
    matches!(
        ch,
        '\n' | '\r' | '\u{b}' | '\u{c}' | '\u{1c}'..='\u{1e}' | '\u{85}' | '\u{2028}' | '\u{2029}'
    )
}

fn read_inbox(workspace: &Path, args: &Args) -> Result<String, Fail> {
    let inbox = inbox_path(workspace, args.required("agent_id")?);
    if !inbox.exists() {
        return Ok(pretty(&json!({"messages": [], "count": 0})));
    }
    let text = decode_utf8(&fs::read(&inbox).map_err(|error| os_error(&inbox, error))?)?;
    let messages: Vec<Value> = text
        .split(is_line_break)
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    Ok(pretty(
        &json!({"messages": messages, "count": messages.len()}),
    ))
}

fn call(name: &str, workspace: Option<&Path>, args: &Map<String, Value>) -> Result<String, Fail> {
    let Some(workspace) = workspace else {
        return Ok(error_json(UNBOUND));
    };
    let args = Args::new(name, args);
    // The Python senders and readers do not take the graph lock.
    match name {
        "view_agent_graph" => return view(workspace),
        "send_message_to_agent" => return send(workspace, &args),
        "read_agent_inbox" => return read_inbox(workspace, &args),
        _ => {}
    }
    let _guard = GRAPH_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    match name {
        "register_agent" => register(workspace, &args),
        "agent_finish" => finish(workspace, &args),
        "stop_agent" => stop(workspace, &args),
        _ => Err(python_error("ValueError", format!("unknown tool: {name}"))),
    }
}

fn send_message_tool() -> ToolRef {
    let empty = || Some(json!(""));
    python_tool(
        "send_message_to_agent",
        "Send a message to another agent's inbox.\n\nWHEN TO USE: To coordinate with peer or child agents — share findings,\ngive instructions, or ask questions.\n\nArgs:\n    target_agent_id: The recipient agent ID\n    message: The message content\n    message_type: query, instruction, or information\n    priority: low, normal, high\n    sender_id: Your agent ID",
        &[
            ("target_agent_id", None),
            ("message", None),
            ("message_type", Some(json!("information"))),
            ("priority", Some(json!("normal"))),
            ("sender_id", empty()),
        ],
        call,
    )
}

fn agent_finish_tool() -> ToolRef {
    let empty = || Some(json!(""));
    let empty_list = || Some(json!("[]"));
    python_tool(
        "agent_finish",
        "Complete an agent's task with a structured completion report.\n\nWHEN TO USE: When a specialist agent finishes its task. Files a\nstructured report to the parent agent.\n\nArgs:\n    agent_id: The agent completing its task\n    result_summary: Summary of what was accomplished\n    findings_json: JSON array of key findings\n    open_items_json: JSON array of items still unresolved\n    success: Whether the task succeeded\n    recommendations: Follow-up recommendations",
        &[
            ("agent_id", None),
            ("result_summary", None),
            ("findings_json", empty_list()),
            ("open_items_json", empty_list()),
            ("success", Some(json!(true))),
            ("recommendations", empty()),
        ],
        call,
    )
}

pub fn tools() -> Vec<ToolRef> {
    let empty = || Some(json!(""));
    let empty_list = || Some(json!("[]"));
    vec![
        python_tool(
            "register_agent",
            "Register a new agent in the agent graph.\n\nWHEN TO USE: When spawning a new specialist sub-agent.\n\nArgs:\n    agent_id: Unique identifier for the agent\n    name: Human-readable agent name\n    task: Description of the agent's assigned task\n    parent_id: ID of the parent agent (empty for root)\n    skills_json: JSON array of skill names (max 5 kept)",
            &[
                ("agent_id", None),
                ("name", None),
                ("task", None),
                ("parent_id", empty()),
                ("skills_json", empty_list()),
            ],
            call,
        ),
        python_tool(
            "view_agent_graph",
            "View the current agent tree with statuses.\n\nWHEN TO USE: To understand which agents are running, waiting,\ncompleted, or crashed. Shows the hierarchy and task assignments.",
            &[],
            call,
        ),
        send_message_tool(),
        agent_finish_tool(),
        python_tool(
            "stop_agent",
            "Gracefully stop an agent (and optionally its descendants).\n\nWHEN TO USE: When an agent's task is no longer needed or the\noperation should be aborted.\n\nArgs:\n    agent_id: The agent to stop\n    cascade: If True, stop all descendant agents first (leaves-first)\n    reason: Why the agent is being stopped",
            &[
                ("agent_id", None),
                ("cascade", Some(json!(true))),
                ("reason", empty()),
            ],
            call,
        ),
        python_tool(
            "read_agent_inbox",
            "Read pending messages in an agent's inbox.\n\nWHEN TO USE: To check for coordination messages, completion reports,\nor instructions from other agents.\n\nArgs:\n    agent_id: The agent whose inbox to read",
            &[("agent_id", None)],
            call,
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::python_call::recorded;
    use crate::python_tool::parity;

    #[test]
    fn agent_graph_tools_match_recorded_python_calls() {
        let fixture: Value =
            serde_json::from_str(include_str!("../../fixtures/parity-units/agent_graph.json"))
                .unwrap();
        parity::assert_specs_match(&fixture, &tools());
        for case in fixture["cases"].as_array().unwrap() {
            let workspace = tempfile::tempdir().unwrap();
            let root = workspace.path();
            recorded::write_files(root, &case["files"]);
            let mut actual = recorded::outcome(call(
                case["tool"].as_str().unwrap(),
                Some(root),
                case["args"].as_object().unwrap(),
            ));
            actual["files_after"] = recorded::files_after(root);
            assert_eq!(
                recorded::mask(&actual, root.to_str().unwrap()),
                case["expected"],
                "{}: {}",
                case["tool"],
                case["name"]
            );
        }
    }

    #[tokio::test]
    async fn graph_call_registers_in_the_bound_workspace() {
        let workspace = tempfile::tempdir().unwrap();
        let args = json!({"agent_id": "a1", "name": "Recon", "task": "map"});
        let reply = parity::invoke_in_graph(
            tools(),
            "register_agent",
            args.clone(),
            Some(workspace.path()),
        )
        .await;
        assert!(reply.contains("\"registered\": true"), "{reply}");
        assert!(workspace.path().join("agents/a1").is_dir());
        let unbound = parity::invoke_in_graph(tools(), "register_agent", args, None).await;
        assert!(unbound.contains(UNBOUND), "{unbound}");
    }
}
