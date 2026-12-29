//! Per-agent task list persisted at workspace/<agent_name>/todos.json.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use quantum_agent_harness::quantum_agent_llm::tool::ToolRuntime;
use serde_json::{Map, Value, json};
use uuid::Uuid;

const UNBOUND: &str = "no engagement workspace is bound to this tool call; the run state carries workspace_path and EngagementContextMiddleware binds it per call";
const VALID_PRIORITIES: [&str; 4] = ["critical", "high", "low", "medium"];

static TODO_LOCK: Mutex<()> = Mutex::new(());

fn json_text(value: &Value) -> String {
    serde_json::to_string_pretty(value)
        .unwrap_or_else(|_| "{\"error\":\"todo json failed\"}".into())
}

fn error_json(message: impl AsRef<str>) -> String {
    json_text(&json!({"error": message.as_ref()}))
}

fn workspace_root(workspace: Option<&Path>) -> Result<&Path, String> {
    match workspace {
        Some(path) if !path.as_os_str().is_empty() => Ok(path),
        _ => Err(UNBOUND.into()),
    }
}

fn python_isspace(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch, '\u{001C}'..='\u{001F}')
}

fn python_strip(value: &str) -> &str {
    value.trim_matches(python_isspace)
}

fn safe_agent(agent_name: &str) -> &str {
    let stripped = python_strip(agent_name);
    if stripped.is_empty() {
        "default"
    } else {
        stripped
    }
}

fn todos_path(workspace: &Path, agent_name: &str) -> PathBuf {
    workspace.join(safe_agent(agent_name)).join("todos.json")
}

fn now_seconds() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_secs_f64())
}

fn with_lock<T>(body: impl FnOnce() -> T) -> T {
    let _guard = TODO_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    body()
}

fn load(workspace: &Path, agent_name: &str) -> Result<Vec<Value>, String> {
    let path = todos_path(workspace, agent_name);
    if !path.exists() {
        return Ok(Vec::new());
    }
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(_) => return Ok(Vec::new()),
    };
    match serde_json::from_str::<Value>(&text) {
        Err(_) => Ok(Vec::new()),
        Ok(Value::Array(items)) => Ok(items),
        Ok(_) => Err("todos.json is not a list".into()),
    }
}

fn save(workspace: &Path, agent_name: &str, todos: &[Value]) -> Result<(), String> {
    let path = todos_path(workspace, agent_name);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let tmp = path.with_extension("tmp");
    let encoded = serde_json::to_string_pretty(todos).map_err(|error| error.to_string())?;
    fs::write(&tmp, encoded).map_err(|error| error.to_string())?;
    replace_file(&tmp, &path)
}

fn replace_file(tmp: &Path, path: &Path) -> Result<(), String> {
    match fs::rename(tmp, path) {
        Ok(()) => Ok(()),
        Err(error) => {
            if path.exists() {
                fs::remove_file(path).map_err(|remove| remove.to_string())?;
                fs::rename(tmp, path).map_err(|rename| rename.to_string())
            } else {
                let _ = fs::remove_file(tmp);
                Err(error.to_string())
            }
        }
    }
}

fn todo_id(item: &Value) -> Result<&str, String> {
    item.get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| "todo item is missing id".into())
}

fn json_truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64().is_some_and(|n| n != 0.0),
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(map)) => !map.is_empty(),
    }
}

fn priority_rank(item: &Value) -> u8 {
    match item
        .get("priority")
        .and_then(Value::as_str)
        .unwrap_or("medium")
    {
        "critical" => 0,
        "high" => 1,
        "low" => 3,
        _ => 2,
    }
}

fn listed_todo(item: &Value) -> Result<Value, String> {
    let object = item
        .as_object()
        .ok_or_else(|| "todo item is not an object".to_string())?;
    let id = object
        .get("id")
        .cloned()
        .ok_or_else(|| "todo item is missing id".to_string())?;
    let description = object
        .get("description")
        .cloned()
        .ok_or_else(|| "todo item is missing description".to_string())?;
    Ok(json!({
        "id": id,
        "description": description,
        "priority": object.get("priority").cloned().unwrap_or_else(|| json!("medium")),
        "done": object.get("done").cloned().unwrap_or(Value::Bool(false)),
        "created_at": object.get("created_at").cloned().unwrap_or(Value::Null),
    }))
}

fn create_todo_inner(
    workspace: &Path,
    description: &str,
    agent_name: &str,
    priority: &str,
) -> Result<Value, String> {
    let pri = priority.to_lowercase();
    if !matches!(pri.as_str(), "low" | "medium" | "high" | "critical") {
        return Ok(json!({
            "error": format!("invalid priority: {pri}"),
            "valid": VALID_PRIORITIES,
        }));
    }
    let todo = json!({
        "id": &Uuid::new_v4().to_string()[..8],
        "description": description,
        "priority": pri,
        "done": false,
        "created_at": now_seconds(),
    });
    with_lock(|| {
        let mut todos = load(workspace, agent_name)?;
        todos.push(todo.clone());
        save(workspace, agent_name, &todos)?;
        Ok(json!({
            "created": true,
            "todo": {
                "id": todo["id"],
                "description": description,
                "priority": pri,
            }
        }))
    })
}

pub fn create_todo(
    workspace: Option<&Path>,
    description: &str,
    agent_name: &str,
    priority: &str,
) -> String {
    match workspace_root(workspace)
        .and_then(|root| create_todo_inner(root, description, agent_name, priority))
    {
        Ok(value) => json_text(&value),
        Err(error) => error_json(error),
    }
}

fn list_todos_inner(workspace: &Path, agent_name: &str, show_done: bool) -> Result<Value, String> {
    let mut todos = load(workspace, agent_name)?;
    if !show_done {
        todos.retain(|item| !json_truthy(item.get("done")));
    }
    todos.sort_by_key(priority_rank);
    let listed = todos
        .iter()
        .map(listed_todo)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(json!({
        "agent": agent_name,
        "total": listed.len(),
        "todos": listed,
    }))
}

pub fn list_todos(workspace: Option<&Path>, agent_name: &str, show_done: bool) -> String {
    match workspace_root(workspace).and_then(|root| list_todos_inner(root, agent_name, show_done)) {
        Ok(value) => json_text(&value),
        Err(error) => error_json(error),
    }
}

fn mark_todo_done_inner(
    workspace: &Path,
    todo_id_value: &str,
    agent_name: &str,
) -> Result<Value, String> {
    with_lock(|| {
        let mut todos = load(workspace, agent_name)?;
        for item in &mut todos {
            if todo_id(item)? == todo_id_value {
                let object = item
                    .as_object_mut()
                    .ok_or_else(|| "todo item is not an object".to_string())?;
                object.insert("done".into(), Value::Bool(true));
                object.insert("completed_at".into(), json!(now_seconds()));
                save(workspace, agent_name, &todos)?;
                return Ok(json!({"done": true, "id": todo_id_value}));
            }
        }
        Ok(json!({"error": format!("todo not found: {todo_id_value}")}))
    })
}

pub fn mark_todo_done(workspace: Option<&Path>, todo_id_value: &str, agent_name: &str) -> String {
    match workspace_root(workspace)
        .and_then(|root| mark_todo_done_inner(root, todo_id_value, agent_name))
    {
        Ok(value) => json_text(&value),
        Err(error) => error_json(error),
    }
}

fn delete_todo_inner(
    workspace: &Path,
    todo_id_value: &str,
    agent_name: &str,
) -> Result<Value, String> {
    with_lock(|| {
        let todos = load(workspace, agent_name)?;
        let original_len = todos.len();
        let mut kept = Vec::with_capacity(original_len);
        for item in todos {
            if todo_id(&item)? != todo_id_value {
                kept.push(item);
            }
        }
        if kept.len() == original_len {
            return Ok(json!({"error": format!("todo not found: {todo_id_value}")}));
        }
        save(workspace, agent_name, &kept)?;
        Ok(json!({"deleted": true, "id": todo_id_value}))
    })
}

pub fn delete_todo(workspace: Option<&Path>, todo_id_value: &str, agent_name: &str) -> String {
    match workspace_root(workspace)
        .and_then(|root| delete_todo_inner(root, todo_id_value, agent_name))
    {
        Ok(value) => json_text(&value),
        Err(error) => error_json(error),
    }
}

fn arg_str<'a>(args: &'a Map<String, Value>, key: &str, default: &'a str) -> &'a str {
    args.get(key).and_then(Value::as_str).unwrap_or(default)
}

fn arg_bool(args: &Map<String, Value>, key: &str, default: bool) -> bool {
    args.get(key).and_then(Value::as_bool).unwrap_or(default)
}

fn bound_workspace(state: &Value) -> Option<&Path> {
    state
        .get("workspace_path")
        .and_then(Value::as_str)
        .filter(|path| !path.is_empty())
        .map(Path::new)
}

fn create_todo_tool() -> ToolRef {
    tool_fn(
        "create_todo",
        "Create a TODO item for the calling agent.\n\nWHEN TO USE: When you identify a task to track — a test to run,\nan endpoint to revisit, a finding to verify later.\n\nArgs:\n    description: What needs to be done\n    agent_name: The agent creating this task (defaults to 'default')\n    priority: One of: low, medium, high, critical",
        json!({
            "type": "object",
            "properties": {
                "description": {"type": "string"},
                "agent_name": {"type": "string", "default": "default"},
                "priority": {"type": "string", "default": "medium"}
            },
            "required": ["description"]
        }),
        |args, runtime: ToolRuntime| async move {
            Ok::<_, Fail>(Value::String(create_todo(
                bound_workspace(&runtime.state),
                arg_str(&args, "description", ""),
                arg_str(&args, "agent_name", "default"),
                arg_str(&args, "priority", "medium"),
            )))
        },
    )
    .into_ref()
}

fn list_todos_tool() -> ToolRef {
    tool_fn(
        "list_todos",
        "List task items for an agent.\n\nArgs:\n    agent_name: The agent whose TODOs to list\n    show_done: Include completed TODOs (default False)",
        json!({
            "type": "object",
            "properties": {
                "agent_name": {"type": "string", "default": "default"},
                "show_done": {"type": "boolean", "default": false}
            }
        }),
        |args, runtime: ToolRuntime| async move {
            Ok::<_, Fail>(Value::String(list_todos(
                bound_workspace(&runtime.state),
                arg_str(&args, "agent_name", "default"),
                arg_bool(&args, "show_done", false),
            )))
        },
    )
    .into_ref()
}

fn mark_todo_done_tool() -> ToolRef {
    tool_fn(
        "mark_todo_done",
        "Mark a TODO item as completed.\n\nArgs:\n    todo_id: The ID of the task to complete\n    agent_name: The agent that owns the TODO",
        json!({
            "type": "object",
            "properties": {
                "todo_id": {"type": "string"},
                "agent_name": {"type": "string", "default": "default"}
            },
            "required": ["todo_id"]
        }),
        |args, runtime: ToolRuntime| async move {
            Ok::<_, Fail>(Value::String(mark_todo_done(
                bound_workspace(&runtime.state),
                arg_str(&args, "todo_id", ""),
                arg_str(&args, "agent_name", "default"),
            )))
        },
    )
    .into_ref()
}

fn delete_todo_tool() -> ToolRef {
    tool_fn(
        "delete_todo",
        "Delete a TODO item.\n\nArgs:\n    todo_id: The ID of the task to delete\n    agent_name: The agent that owns the TODO",
        json!({
            "type": "object",
            "properties": {
                "todo_id": {"type": "string"},
                "agent_name": {"type": "string", "default": "default"}
            },
            "required": ["todo_id"]
        }),
        |args, runtime: ToolRuntime| async move {
            Ok::<_, Fail>(Value::String(delete_todo(
                bound_workspace(&runtime.state),
                arg_str(&args, "todo_id", ""),
                arg_str(&args, "agent_name", "default"),
            )))
        },
    )
    .into_ref()
}

pub fn tools() -> Vec<ToolRef> {
    vec![
        create_todo_tool(),
        list_todos_tool(),
        mark_todo_done_tool(),
        delete_todo_tool(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::roles;
    use crate::{AgentBuild, build_agent};
    use quantum_agent_harness::prelude::{
        BackendRef, GenericFakeChatModel, ModelInfo, StateBackend, messages,
    };
    use std::sync::Arc;

    const TODO_NAMES: [&str; 4] = ["create_todo", "list_todos", "mark_todo_done", "delete_todo"];

    fn parse(raw: &str) -> Value {
        serde_json::from_str(raw).expect("todo json")
    }

    fn read_todos(workspace: &Path, agent: &str) -> Value {
        serde_json::from_str(
            &fs::read_to_string(workspace.join(agent).join("todos.json")).expect("todos.json"),
        )
        .expect("todos json")
    }

    fn tool_json(text: &str) -> Value {
        let trimmed = text.trim();
        if let Ok(value) = serde_json::from_str::<Value>(trimmed) {
            return value;
        }
        let start = trimmed.find('{').expect("todo tool json");
        let end = trimmed.rfind('}').expect("todo tool json");
        serde_json::from_str(&trimmed[start..=end]).expect("todo tool json")
    }

    async fn invoke_todo_text(name: &str, args: Value, workspace: Option<&str>) -> String {
        let graph = build_agent(AgentBuild {
            model: Arc::new(GenericFakeChatModel::new([
                messages::ai("", None, &[messages::ToolCall::new(name, args, "todo-1")]),
                json!("Recorded."),
            ])),
            role: "analyst".into(),
            system_prompt: "Use TODO tools as data.".into(),
            backend: Arc::new(StateBackend) as BackendRef,
            subagents: vec![],
            tools: tools(),
            model_info: ModelInfo::default(),
            step_budget: None,
            budget: None,
            sandbox_notification: None,
            model_override: None,
            run_controls: None,
        })
        .expect("graph");
        let mut state = json!({"messages":[{"role":"user","content":"Track the task"}]});
        if let Some(workspace) = workspace {
            state["workspace_path"] = json!(workspace);
        }
        let output = Arc::new(graph).invoke(state).await.expect("invoke").value;
        let message = output["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|message| message.get("tool_call_id").and_then(Value::as_str) == Some("todo-1"))
            .unwrap();
        messages::content_text(message)
    }

    async fn invoke_todo(name: &str, args: Value, workspace: Option<&str>) -> Value {
        tool_json(&invoke_todo_text(name, args, workspace).await)
    }

    #[test]
    fn tools_export_four_todo_names() {
        let names: Vec<_> = tools().iter().map(|tool| tool.name().to_string()).collect();
        assert_eq!(names, TODO_NAMES);
    }

    #[test]
    fn tool_schemas_match_python_defaults() {
        let exported = tools();
        let create = exported[0].args_schema();
        assert_eq!(create["required"], json!(["description"]));
        assert_eq!(create["properties"]["agent_name"]["default"], "default");
        assert_eq!(create["properties"]["priority"]["default"], "medium");
        let list = exported[1].args_schema();
        assert_eq!(list["properties"]["agent_name"]["default"], "default");
        assert_eq!(list["properties"]["show_done"]["default"], false);
        let mark = exported[2].args_schema();
        assert_eq!(mark["required"], json!(["todo_id"]));
        assert_eq!(mark["properties"]["agent_name"]["default"], "default");
        let delete = exported[3].args_schema();
        assert_eq!(delete["required"], json!(["todo_id"]));
        assert_eq!(delete["properties"]["agent_name"]["default"], "default");
        for tool in &exported {
            assert!(
                tool.args_schema()["properties"]
                    .as_object()
                    .unwrap()
                    .get("workspace_path")
                    .is_none(),
                "{} schema exposes workspace_path",
                tool.name()
            );
        }
        assert_eq!(
            exported[0].description(),
            "Create a TODO item for the calling agent.\n\nWHEN TO USE: When you identify a task to track — a test to run,\nan endpoint to revisit, a finding to verify later.\n\nArgs:\n    description: What needs to be done\n    agent_name: The agent creating this task (defaults to 'default')\n    priority: One of: low, medium, high, critical"
        );
        assert_eq!(
            exported[1].description(),
            "List task items for an agent.\n\nArgs:\n    agent_name: The agent whose TODOs to list\n    show_done: Include completed TODOs (default False)"
        );
        assert_eq!(
            exported[2].description(),
            "Mark a TODO item as completed.\n\nArgs:\n    todo_id: The ID of the task to complete\n    agent_name: The agent that owns the TODO"
        );
        assert_eq!(
            exported[3].description(),
            "Delete a TODO item.\n\nArgs:\n    todo_id: The ID of the task to delete\n    agent_name: The agent that owns the TODO"
        );
    }

    #[test]
    fn create_writes_agent_todos_json() {
        let workspace = tempfile::tempdir().unwrap();
        let created = parse(&create_todo(
            Some(workspace.path()),
            "revisit /api",
            "recon",
            "HIGH",
        ));
        assert_eq!(created["created"], true);
        assert_eq!(created["todo"]["description"], "revisit /api");
        assert_eq!(created["todo"]["priority"], "high");
        let id = created["todo"]["id"].as_str().unwrap();
        assert_eq!(id.len(), 8);
        let stored = read_todos(workspace.path(), "recon");
        assert_eq!(stored[0]["id"], id);
        assert_eq!(stored[0]["done"], false);
        assert!(stored[0]["created_at"].as_f64().is_some());
        assert!(!workspace.path().join("recon").join("todos.tmp").exists());
    }

    #[test]
    fn invalid_priority_writes_no_file() {
        let workspace = tempfile::tempdir().unwrap();
        let urgent = parse(&create_todo(
            Some(workspace.path()),
            "task",
            "default",
            "URGENT",
        ));
        assert_eq!(urgent["error"], "invalid priority: urgent");
        assert_eq!(
            urgent["valid"],
            json!(["critical", "high", "low", "medium"])
        );
        let padded = parse(&create_todo(
            Some(workspace.path()),
            "task",
            "default",
            " Medium ",
        ));
        assert_eq!(padded["error"], "invalid priority:  medium ");
        assert!(!workspace.path().join("default").join("todos.json").exists());
    }

    #[test]
    fn padded_agent_name_uses_stripped_directory() {
        let workspace = tempfile::tempdir().unwrap();
        parse(&create_todo(
            Some(workspace.path()),
            "scan host",
            "  recon  ",
            "medium",
        ));
        assert!(workspace.path().join("recon").join("todos.json").is_file());
        let listed_padded = parse(&list_todos(Some(workspace.path()), "  recon  ", false));
        let listed = parse(&list_todos(Some(workspace.path()), "recon", false));
        assert_eq!(listed_padded["agent"], "  recon  ");
        assert_eq!(listed_padded["todos"], listed["todos"]);
        parse(&create_todo(Some(workspace.path()), "blank", "   ", "low"));
        assert!(
            workspace
                .path()
                .join("default")
                .join("todos.json")
                .is_file()
        );
        parse(&create_todo(
            Some(workspace.path()),
            "sep",
            "\u{001c}ops\u{001f}",
            "low",
        ));
        assert!(workspace.path().join("ops").join("todos.json").is_file());
    }

    #[test]
    fn agents_do_not_share_todos() {
        let workspace = tempfile::tempdir().unwrap();
        parse(&create_todo(
            Some(workspace.path()),
            "recon task",
            "recon",
            "medium",
        ));
        parse(&create_todo(
            Some(workspace.path()),
            "exploit task",
            "exploit",
            "high",
        ));
        let recon = parse(&list_todos(Some(workspace.path()), "recon", false));
        let exploit = parse(&list_todos(Some(workspace.path()), "exploit", false));
        assert_eq!(recon["total"], 1);
        assert_eq!(recon["todos"][0]["description"], "recon task");
        assert_eq!(exploit["total"], 1);
        assert_eq!(exploit["todos"][0]["description"], "exploit task");
    }

    #[test]
    fn list_hides_done_and_sorts_priority() {
        let workspace = tempfile::tempdir().unwrap();
        let dir = workspace.path().join("default");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("todos.json"),
            serde_json::to_string_pretty(&json!([
                {"id": "m1", "description": "medium-1", "priority": "medium", "done": false, "created_at": 1.0},
                {"id": "u1", "description": "unknown", "priority": "urgent", "done": false, "created_at": 2.0},
                {"id": "m2", "description": "medium-2", "priority": "medium", "done": false, "created_at": 3.0},
                {"id": "h1", "description": "high", "priority": "high", "done": false, "created_at": 4.0},
                {"id": "d1", "description": "done", "priority": "critical", "done": true, "created_at": 5.0, "completed_at": 6.0},
                {"id": "n1", "description": "missing-priority", "done": false, "created_at": 7.0}
            ]))
            .unwrap(),
        )
        .unwrap();
        let open = parse(&list_todos(Some(workspace.path()), "default", false));
        let ids: Vec<_> = open["todos"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["id"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(ids, ["h1", "m1", "u1", "m2", "n1"]);
        assert_eq!(open["todos"][2]["priority"], "urgent");
        assert_eq!(open["todos"][4]["priority"], "medium");
        let all = parse(&list_todos(Some(workspace.path()), "default", true));
        assert_eq!(all["total"], 6);
        assert!(
            all["todos"]
                .as_array()
                .unwrap()
                .iter()
                .all(|item| item.get("completed_at").is_none())
        );
    }

    #[test]
    fn mark_and_delete_round_trip() {
        let workspace = tempfile::tempdir().unwrap();
        let created = parse(&create_todo(
            Some(workspace.path()),
            "verify finding",
            "default",
            "critical",
        ));
        let id = created["todo"]["id"].as_str().unwrap().to_string();
        let marked = parse(&mark_todo_done(Some(workspace.path()), &id, "default"));
        assert_eq!(marked, json!({"done": true, "id": id}));
        let stored = read_todos(workspace.path(), "default");
        assert_eq!(stored[0]["done"], true);
        assert!(stored[0]["completed_at"].as_f64().is_some());
        let hidden = parse(&list_todos(Some(workspace.path()), "default", false));
        assert_eq!(hidden["total"], 0);
        let shown = parse(&list_todos(Some(workspace.path()), "default", true));
        assert_eq!(shown["total"], 1);
        assert!(shown["todos"][0].get("completed_at").is_none());
        let missing = parse(&mark_todo_done(
            Some(workspace.path()),
            "missing",
            "default",
        ));
        assert_eq!(missing["error"], "todo not found: missing");
        let deleted = parse(&delete_todo(Some(workspace.path()), &id, "default"));
        assert_eq!(deleted, json!({"deleted": true, "id": id}));
        let gone = parse(&delete_todo(Some(workspace.path()), &id, "default"));
        assert_eq!(gone["error"], format!("todo not found: {id}"));
    }

    #[test]
    fn missing_empty_and_corrupt_files_list_empty() {
        let workspace = tempfile::tempdir().unwrap();
        let empty = parse(&list_todos(Some(workspace.path()), "default", false));
        assert_eq!(empty["total"], 0);
        let dir = workspace.path().join("default");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("todos.json"), "").unwrap();
        assert_eq!(
            parse(&list_todos(Some(workspace.path()), "default", false))["total"],
            0
        );
        fs::write(dir.join("todos.json"), "{not json").unwrap();
        assert_eq!(
            parse(&list_todos(Some(workspace.path()), "default", false))["total"],
            0
        );
        let created = parse(&create_todo(
            Some(workspace.path()),
            "recover",
            "default",
            "medium",
        ));
        assert_eq!(created["created"], true);
        assert_eq!(
            read_todos(workspace.path(), "default")
                .as_array()
                .unwrap()
                .len(),
            1
        );
        fs::write(dir.join("todos.json"), "{\"a\": 1}").unwrap();
        let object = parse(&list_todos(Some(workspace.path()), "default", false));
        assert_eq!(object["error"], "todos.json is not a list");
    }

    #[test]
    fn unbound_workspace_returns_json_error() {
        for raw in [
            create_todo(None, "task", "default", "medium"),
            list_todos(None, "default", false),
            mark_todo_done(None, "abcd1234", "default"),
            delete_todo(None, "abcd1234", "default"),
            create_todo(Some(Path::new("")), "task", "default", "medium"),
        ] {
            assert_eq!(parse(&raw)["error"], UNBOUND);
        }
    }

    #[test]
    fn tools_stay_unattached_on_live_roles() {
        let backend: BackendRef = Arc::new(StateBackend);
        for role in ["analyst", "recon", "exploit"] {
            let names: Vec<_> = roles::standard_tools(role, &[], &[], &[], &backend)
                .iter()
                .map(|tool| tool.name().to_string())
                .collect();
            for name in TODO_NAMES {
                assert!(
                    !names.iter().any(|attached| attached == name),
                    "{role} attached {name}"
                );
            }
        }
    }

    #[tokio::test]
    async fn tool_refs_bind_workspace_and_ignore_foreign_path() {
        let workspace = tempfile::tempdir().unwrap();
        let foreign = tempfile::tempdir().unwrap();
        let created = invoke_todo(
            "create_todo",
            json!({
                "description": "bound task",
                "agent_name": "recon",
                "workspace_path": foreign.path().to_str().unwrap()
            }),
            Some(workspace.path().to_str().unwrap()),
        )
        .await;
        assert_eq!(created["created"], true);
        assert!(workspace.path().join("recon").join("todos.json").is_file());
        assert!(!foreign.path().join("recon").join("todos.json").exists());
        let listed = invoke_todo(
            "list_todos",
            json!({"agent_name": "recon"}),
            Some(workspace.path().to_str().unwrap()),
        )
        .await;
        assert_eq!(listed["total"], 1);
        let unbound = invoke_todo("list_todos", json!({}), None).await;
        assert_eq!(unbound["error"], UNBOUND);
        let missing = invoke_todo_text(
            "create_todo",
            json!({}),
            Some(workspace.path().to_str().unwrap()),
        )
        .await;
        assert!(
            missing.contains("Error invoking tool 'create_todo'")
                && missing.contains("description")
                && missing.to_lowercase().contains("required"),
            "{missing}"
        );
    }
}
