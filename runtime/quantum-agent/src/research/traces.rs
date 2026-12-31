//! Searchable cross-agent trace store on the bound run workspace.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use quantum_agent_harness::quantum_agent_llm::tool::ToolRuntime;
use regex::Regex;
use serde_json::{Map, Value, json};
use uuid::Uuid;

const MAX_CONTENT: usize = 16_000;
const UNBOUND: &str = "no engagement workspace is bound to this tool call; the run state carries workspace_path and EngagementContextMiddleware binds it per call";
const KINDS: [&str; 5] = [
    "decision",
    "hypothesis",
    "negative_result",
    "observation",
    "tool_result",
];

static SAFE_ID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9._-]{0,79}$").expect("session id regex"));
static APPEND_LOCK: Mutex<()> = Mutex::new(());

pub struct AppendTrace<'a> {
    pub session_id: &'a str,
    pub content: &'a str,
    pub agent: &'a str,
    pub objective_id: &'a str,
    pub kind: &'a str,
    pub tool_name: &'a str,
    pub target: &'a str,
}

fn json_text(value: &Value) -> String {
    serde_json::to_string_pretty(value)
        .unwrap_or_else(|_| "{\"error\":\"trace json failed\"}".into())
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

fn traces_dir(workspace: &Path) -> PathBuf {
    workspace.join("traces")
}

fn index_path(workspace: &Path) -> PathBuf {
    traces_dir(workspace).join("index.json")
}

fn session_path(workspace: &Path, session_id: &str) -> Result<PathBuf, String> {
    if !SAFE_ID.is_match(session_id) {
        return Err("session_id must be a canonical identifier".into());
    }
    Ok(traces_dir(workspace)
        .join("sessions")
        .join(format!("{session_id}.jsonl")))
}

fn python_isspace(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch, '\u{001C}'..='\u{001F}')
}

fn python_strip(value: &str) -> &str {
    value.trim_matches(python_isspace)
}

fn python_split(value: &str) -> impl Iterator<Item = &str> {
    value.split(python_isspace).filter(|part| !part.is_empty())
}

pub(crate) fn python_ensure_ascii(encoded: &str) -> String {
    let mut out = String::with_capacity(encoded.len());
    for ch in encoded.chars() {
        if ch == '\u{007F}' {
            out.push_str("\\u007f");
        } else if ch.is_ascii() {
            out.push(ch);
        } else {
            let mut units = [0u16; 2];
            for unit in ch.encode_utf16(&mut units) {
                out.push_str(&format!("\\u{unit:04x}"));
            }
        }
    }
    out
}

fn clip(value: &str, max_chars: usize) -> String {
    python_strip(value).chars().take(max_chars).collect()
}

fn char_len(value: &str) -> usize {
    value.chars().count()
}

fn now_seconds() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_secs_f64())
}

fn read_index(path: &Path) -> Result<Map<String, Value>, String> {
    if !path.is_file() {
        return Ok(Map::new());
    }
    let text =
        fs::read_to_string(path).map_err(|error| format!("trace index is unreadable: {error}"))?;
    let loaded: Value = serde_json::from_str(&text)
        .map_err(|error| format!("trace index is unreadable: {error}"))?;
    Ok(match loaded {
        Value::Object(map) => map,
        _ => Map::new(),
    })
}

fn sessions_map(index: &Map<String, Value>) -> Map<String, Value> {
    match index.get("sessions") {
        Some(Value::Object(sessions)) => sessions.clone(),
        _ => Map::new(),
    }
}

fn sorted_value(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<_> = map.keys().cloned().collect();
            keys.sort();
            let mut sorted = Map::new();
            for key in keys {
                sorted.insert(key.clone(), sorted_value(&map[&key]));
            }
            Value::Object(sorted)
        }
        Value::Array(items) => Value::Array(items.iter().map(sorted_value).collect()),
        other => other.clone(),
    }
}

fn write_index(path: &Path, index: &Map<String, Value>) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let tmp = path.with_file_name(format!(
        ".{}.{}.tmp",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("index.json"),
        Uuid::new_v4().simple()
    ));
    let body = python_ensure_ascii(
        &serde_json::to_string_pretty(&sorted_value(&Value::Object(index.clone())))
            .map_err(|error| error.to_string())?,
    );
    fs::write(&tmp, body).map_err(|error| error.to_string())?;
    fs::rename(&tmp, path).map_err(|error| {
        let _ = fs::remove_file(&tmp);
        error.to_string()
    })?;
    Ok(())
}

fn read_jsonl(path: &Path) -> Vec<Value> {
    if !path.is_file() {
        return Vec::new();
    }
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut events = Vec::new();
    for line in text.lines() {
        if python_strip(line).is_empty() {
            continue;
        }
        if let Ok(Value::Object(event)) = serde_json::from_str::<Value>(line) {
            events.push(Value::Object(event));
        }
    }
    events
}

fn as_f64(value: Option<&Value>) -> f64 {
    match value {
        Some(Value::Number(number)) => number.as_f64().unwrap_or(0.0),
        Some(Value::String(text)) => text.parse().unwrap_or(0.0),
        _ => 0.0,
    }
}

fn as_i64(value: Option<&Value>) -> i64 {
    match value {
        Some(Value::Number(number)) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|float| float as i64))
            .unwrap_or(0),
        Some(Value::String(text)) => text.parse().unwrap_or(0),
        _ => 0,
    }
}

fn clamp_limit(limit: i64, max: i64) -> usize {
    limit.clamp(1, max) as usize
}

fn excerpt(content: &str, query: &str, max_chars: usize) -> String {
    let flat = python_split(content).collect::<Vec<_>>().join(" ");
    let chars: Vec<char> = flat.chars().collect();
    let lower_flat: String = flat.to_lowercase();
    let lower_query = query.to_lowercase();
    let index = lower_flat
        .find(&lower_query)
        .map(|byte| lower_flat[..byte].chars().count());
    let Some(index) = index else {
        return chars.iter().take(max_chars).collect();
    };
    let start = index.saturating_sub(max_chars / 3);
    let excerpt: String = chars.iter().skip(start).take(max_chars).collect();
    let prefix = if start > 0 { "..." } else { "" };
    let suffix = if start + max_chars < chars.len() {
        "..."
    } else {
        ""
    };
    format!("{prefix}{excerpt}{suffix}")
}

fn session_rows(sessions: &Map<String, Value>) -> Vec<Value> {
    sessions
        .values()
        .filter(|row| row.is_object())
        .cloned()
        .collect()
}

fn sort_newest(rows: &mut [Value]) {
    rows.sort_by(|left, right| {
        as_f64(right.get("updated_at"))
            .partial_cmp(&as_f64(left.get("updated_at")))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
}

pub fn append_agent_trace(workspace: Option<&Path>, input: AppendTrace<'_>) -> String {
    match append_inner(workspace, input) {
        Ok(value) => json_text(&value),
        Err(error) => error_json(error),
    }
}

fn append_inner(workspace: Option<&Path>, input: AppendTrace<'_>) -> Result<Value, String> {
    let workspace = workspace_root(workspace)?;
    let session_id = python_strip(input.session_id);
    let path = session_path(workspace, session_id)?;
    let text = python_strip(input.content);
    if text.is_empty() {
        return Err("content is required".into());
    }
    if char_len(text) > MAX_CONTENT {
        return Err(format!("content exceeds {MAX_CONTENT} characters"));
    }
    let mut kind = python_strip(input.kind).to_lowercase();
    if kind.is_empty() {
        kind = "observation".into();
    }
    if !KINDS.contains(&kind.as_str()) {
        return Err(format!(
            "invalid kind: '{kind}' (valid: {})",
            KINDS.join(", ")
        ));
    }
    let recorded_at = now_seconds();
    let event = json!({
        "id": format!("trace-{}", &Uuid::new_v4().simple().to_string()[..12]),
        "session_id": session_id,
        "agent": clip(input.agent, 120),
        "objective_id": clip(input.objective_id, 120),
        "kind": kind,
        "tool": clip(input.tool_name, 120),
        "target": clip(input.target, 200),
        "content": text,
        "recorded_at": recorded_at,
    });
    let _guard = APPEND_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|error| error.to_string())?;
    writeln!(
        file,
        "{}",
        python_ensure_ascii(&serde_json::to_string(&event).map_err(|error| error.to_string())?)
    )
    .map_err(|error| error.to_string())?;
    let mut index = read_index(&index_path(workspace))?;
    let mut sessions = sessions_map(&index);
    let previous = sessions.get(session_id).cloned().unwrap_or(Value::Null);
    let event_count = if previous.is_object() {
        as_i64(previous.get("event_count")) + 1
    } else {
        1
    };
    let agent = event["agent"].as_str().unwrap_or("");
    let objective_id = event["objective_id"].as_str().unwrap_or("");
    sessions.insert(
        session_id.to_string(),
        json!({
            "session_id": session_id,
            "agent": if agent.is_empty() {
                previous.get("agent").and_then(Value::as_str).unwrap_or("")
            } else {
                agent
            },
            "objective_id": if objective_id.is_empty() {
                previous
                    .get("objective_id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
            } else {
                objective_id
            },
            "created_at": if previous.is_object() {
                previous.get("created_at").cloned().unwrap_or(json!(recorded_at))
            } else {
                json!(recorded_at)
            },
            "updated_at": recorded_at,
            "event_count": event_count,
        }),
    );
    index.insert("sessions".into(), Value::Object(sessions));
    write_index(&index_path(workspace), &index)?;
    Ok(json!({
        "appended": true,
        "event": event,
        "event_count": event_count,
    }))
}

pub fn list_agent_traces(
    workspace: Option<&Path>,
    agent: &str,
    objective_id: &str,
    limit: i64,
) -> String {
    match list_inner(workspace, agent, objective_id, limit) {
        Ok(value) => json_text(&value),
        Err(error) => error_json(error),
    }
}

fn list_inner(
    workspace: Option<&Path>,
    agent: &str,
    objective_id: &str,
    limit: i64,
) -> Result<Value, String> {
    let workspace = workspace_root(workspace)?;
    let sessions = sessions_map(&read_index(&index_path(workspace))?);
    let mut rows = session_rows(&sessions);
    if !agent.is_empty() {
        rows.retain(|row| row.get("agent").and_then(Value::as_str) == Some(agent));
    }
    if !objective_id.is_empty() {
        rows.retain(|row| row.get("objective_id").and_then(Value::as_str) == Some(objective_id));
    }
    sort_newest(&mut rows);
    rows.truncate(clamp_limit(limit, 500));
    Ok(json!({"total": rows.len(), "sessions": rows}))
}

pub fn search_agent_traces(
    workspace: Option<&Path>,
    query: &str,
    agent: &str,
    session_id: &str,
    limit: i64,
) -> String {
    match search_inner(workspace, query, agent, session_id, limit) {
        Ok(value) => json_text(&value),
        Err(error) => error_json(error),
    }
}

fn search_inner(
    workspace: Option<&Path>,
    query: &str,
    agent: &str,
    session_id: &str,
    limit: i64,
) -> Result<Value, String> {
    let workspace = workspace_root(workspace)?;
    let query = python_strip(query);
    if query.is_empty() || char_len(query) > 200 {
        return Err("query is required and must be at most 200 characters".into());
    }
    let sessions = sessions_map(&read_index(&index_path(workspace))?);
    let candidate_ids = if !session_id.is_empty() {
        let trimmed = python_strip(session_id);
        session_path(workspace, trimmed)?;
        vec![trimmed.to_string()]
    } else {
        sessions
            .iter()
            .filter(|(_, row)| {
                row.is_object()
                    && (agent.is_empty() || row.get("agent").and_then(Value::as_str) == Some(agent))
            })
            .map(|(sid, _)| sid.clone())
            .collect()
    };
    let mut matches = Vec::new();
    let limit = clamp_limit(limit, 100);
    'sessions: for sid in candidate_ids {
        let Ok(path) = session_path(workspace, &sid) else {
            continue;
        };
        for event in read_jsonl(&path).into_iter().rev() {
            let content = event.get("content").map(value_text).unwrap_or_default();
            if !content.to_lowercase().contains(&query.to_lowercase()) {
                continue;
            }
            if !agent.is_empty()
                && event.get("agent").and_then(Value::as_str) != Some(agent)
                && session_id.is_empty()
            {
                continue;
            }
            matches.push(json!({
                "session_id": sid,
                "agent": event.get("agent").cloned().unwrap_or(json!("")),
                "objective_id": event.get("objective_id").cloned().unwrap_or(json!("")),
                "kind": event.get("kind").cloned().unwrap_or(json!("observation")),
                "tool": event.get("tool").cloned().unwrap_or(json!("")),
                "target": event.get("target").cloned().unwrap_or(json!("")),
                "recorded_at": event.get("recorded_at").cloned().unwrap_or(Value::Null),
                "excerpt": excerpt(&content, query, 240),
            }));
            if matches.len() >= limit {
                break 'sessions;
            }
        }
    }
    Ok(json!({"query": query, "matches": matches.len(), "results": matches}))
}

pub fn get_agent_trace(
    workspace: Option<&Path>,
    session_id: &str,
    offset: i64,
    limit: i64,
) -> String {
    match get_inner(workspace, session_id, offset, limit) {
        Ok(value) => json_text(&value),
        Err(error) => error_json(error),
    }
}

fn get_inner(
    workspace: Option<&Path>,
    session_id: &str,
    offset: i64,
    limit: i64,
) -> Result<Value, String> {
    let workspace = workspace_root(workspace)?;
    let session_id = python_strip(session_id);
    let events = read_jsonl(&session_path(workspace, session_id)?);
    let offset = offset.max(0) as usize;
    let limit = clamp_limit(limit, 500);
    let page = events
        .iter()
        .skip(offset)
        .take(limit)
        .cloned()
        .collect::<Vec<_>>();
    Ok(json!({
        "session_id": session_id,
        "total": events.len(),
        "offset": offset,
        "limit": limit,
        "events": page,
    }))
}

pub fn agent_coordination_brief(workspace: Option<&Path>) -> String {
    match brief_inner(workspace) {
        Ok(value) => json_text(&value),
        Err(error) => error_json(error),
    }
}

fn brief_inner(workspace: Option<&Path>) -> Result<Value, String> {
    let workspace = workspace_root(workspace)?;
    let sessions = sessions_map(&read_index(&index_path(workspace))?);
    let mut rows = session_rows(&sessions);
    sort_newest(&mut rows);
    let mut agent_counts = Map::new();
    for row in &rows {
        let name = row
            .get("agent")
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty())
            .unwrap_or("unknown");
        let count = agent_counts.get(name).and_then(Value::as_i64).unwrap_or(0) + 1;
        agent_counts.insert(name.to_string(), json!(count));
    }
    let mut recent = rows.into_iter().take(10).collect::<Vec<_>>();
    for row in &mut recent {
        let session_id = row
            .get("session_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let events = match session_path(workspace, &session_id) {
            Ok(path) => read_jsonl(&path),
            Err(_) => Vec::new(),
        };
        if let Some(latest) = events.last() {
            let content = latest.get("content").map(value_text).unwrap_or_default();
            if let Some(object) = row.as_object_mut() {
                object.insert(
                    "latest".into(),
                    json!({
                        "kind": latest.get("kind").cloned().unwrap_or(json!("observation")),
                        "tool": latest.get("tool").cloned().unwrap_or(json!("")),
                        "target": latest.get("target").cloned().unwrap_or(json!("")),
                        "excerpt": excerpt(&content, "", 160),
                        "recorded_at": latest.get("recorded_at").cloned().unwrap_or(Value::Null),
                    }),
                );
            }
        }
    }
    Ok(json!({
        "session_count": sessions.values().filter(|row| row.is_object()).count(),
        "agent_counts": agent_counts,
        "recent": recent,
    }))
}

fn value_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => "None".into(),
        other => other.to_string(),
    }
}

fn arg_str<'a>(args: &'a Map<String, Value>, key: &str, default: &'a str) -> &'a str {
    args.get(key).and_then(Value::as_str).unwrap_or(default)
}

fn arg_i64(args: &Map<String, Value>, key: &str, default: i64) -> i64 {
    args.get(key).and_then(Value::as_i64).unwrap_or(default)
}

fn bound_workspace(state: &Value) -> Option<&Path> {
    state
        .get("workspace_path")
        .and_then(Value::as_str)
        .filter(|path| !path.is_empty())
        .map(Path::new)
}

fn append_agent_trace_tool() -> ToolRef {
    tool_fn(
        "append_agent_trace",
        "Append a bounded observation to the searchable cross-agent trace store.",
        json!({
            "type": "object",
            "properties": {
                "session_id": {"type": "string"},
                "content": {"type": "string"},
                "agent": {"type": "string", "default": ""},
                "objective_id": {"type": "string", "default": ""},
                "kind": {"type": "string", "default": "observation"},
                "tool_name": {"type": "string", "default": ""},
                "target": {"type": "string", "default": ""}
            },
            "required": ["session_id", "content"]
        }),
        |args, runtime: ToolRuntime| async move {
            Ok::<_, Fail>(Value::String(append_agent_trace(
                bound_workspace(&runtime.state),
                AppendTrace {
                    session_id: arg_str(&args, "session_id", ""),
                    content: arg_str(&args, "content", ""),
                    agent: arg_str(&args, "agent", ""),
                    objective_id: arg_str(&args, "objective_id", ""),
                    kind: arg_str(&args, "kind", "observation"),
                    tool_name: arg_str(&args, "tool_name", ""),
                    target: arg_str(&args, "target", ""),
                },
            )))
        },
    )
    .into_ref()
}

fn list_agent_traces_tool() -> ToolRef {
    tool_fn(
        "list_agent_traces",
        "List recent agent trace sessions, newest first.",
        json!({
            "type": "object",
            "properties": {
                "agent": {"type": "string", "default": ""},
                "objective_id": {"type": "string", "default": ""},
                "limit": {"type": "integer", "default": 100}
            }
        }),
        |args, runtime: ToolRuntime| async move {
            Ok::<_, Fail>(Value::String(list_agent_traces(
                bound_workspace(&runtime.state),
                arg_str(&args, "agent", ""),
                arg_str(&args, "objective_id", ""),
                arg_i64(&args, "limit", 100),
            )))
        },
    )
    .into_ref()
}

fn search_agent_traces_tool() -> ToolRef {
    tool_fn(
        "search_agent_traces",
        "Search raw observations from other agents with bounded excerpts.",
        json!({
            "type": "object",
            "properties": {
                "query": {"type": "string"},
                "agent": {"type": "string", "default": ""},
                "session_id": {"type": "string", "default": ""},
                "limit": {"type": "integer", "default": 20}
            },
            "required": ["query"]
        }),
        |args, runtime: ToolRuntime| async move {
            Ok::<_, Fail>(Value::String(search_agent_traces(
                bound_workspace(&runtime.state),
                arg_str(&args, "query", ""),
                arg_str(&args, "agent", ""),
                arg_str(&args, "session_id", ""),
                arg_i64(&args, "limit", 20),
            )))
        },
    )
    .into_ref()
}

fn get_agent_trace_tool() -> ToolRef {
    tool_fn(
        "get_agent_trace",
        "Read one agent trace session with bounded pagination.",
        json!({
            "type": "object",
            "properties": {
                "session_id": {"type": "string"},
                "offset": {"type": "integer", "default": 0},
                "limit": {"type": "integer", "default": 200}
            },
            "required": ["session_id"]
        }),
        |args, runtime: ToolRuntime| async move {
            Ok::<_, Fail>(Value::String(get_agent_trace(
                bound_workspace(&runtime.state),
                arg_str(&args, "session_id", ""),
                arg_i64(&args, "offset", 0),
                arg_i64(&args, "limit", 200),
            )))
        },
    )
    .into_ref()
}

fn agent_coordination_brief_tool() -> ToolRef {
    tool_fn(
        "agent_coordination_brief",
        "Return a compact cross-agent coordination view from recent sessions.",
        json!({"type": "object", "properties": {}}),
        |_args, runtime: ToolRuntime| async move {
            Ok::<_, Fail>(Value::String(agent_coordination_brief(bound_workspace(
                &runtime.state,
            ))))
        },
    )
    .into_ref()
}

pub fn tools() -> Vec<ToolRef> {
    vec![
        append_agent_trace_tool(),
        list_agent_traces_tool(),
        search_agent_traces_tool(),
        get_agent_trace_tool(),
        agent_coordination_brief_tool(),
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

    fn parse(raw: &str) -> Value {
        serde_json::from_str(raw).expect("trace json")
    }

    fn append(workspace: &Path, session_id: &str, content: &str) -> Value {
        parse(&append_agent_trace(
            Some(workspace),
            AppendTrace {
                session_id,
                content,
                agent: "",
                objective_id: "",
                kind: "observation",
                tool_name: "",
                target: "",
            },
        ))
    }

    #[test]
    fn append_list_and_get_session() {
        let workspace = tempfile::tempdir().unwrap();
        let appended = parse(&append_agent_trace(
            Some(workspace.path()),
            AppendTrace {
                session_id: "recon-1",
                content: "Server header disclosed nginx/1.25 on /api/v2",
                agent: "recon",
                objective_id: "obj-1",
                kind: "observation",
                tool_name: "http_recon",
                target: "https://api.example.com",
            },
        ));
        assert_eq!(appended["appended"], true);
        assert_eq!(appended["event_count"], 1);
        assert_eq!(appended["event"]["tool"], "http_recon");
        let listed = parse(&list_agent_traces(Some(workspace.path()), "recon", "", 100));
        assert_eq!(listed["total"], 1);
        assert_eq!(listed["sessions"][0]["event_count"], 1);
        let page = parse(&get_agent_trace(Some(workspace.path()), "recon-1", 0, 10));
        assert_eq!(page["total"], 1);
        assert_eq!(page["events"][0]["tool"], "http_recon");
        let index: Value = serde_json::from_str(
            &fs::read_to_string(workspace.path().join("traces/index.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(index["sessions"]["recon-1"]["agent"], "recon");
        assert!(
            fs::read_dir(workspace.path().join("traces"))
                .unwrap()
                .all(|entry| !entry
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .ends_with(".tmp"))
        );
    }

    #[test]
    fn search_returns_bounded_excerpt_across_agents() {
        let workspace = tempfile::tempdir().unwrap();
        append_agent_trace(
            Some(workspace.path()),
            AppendTrace {
                session_id: "recon-1",
                content: &format!(
                    "Found hidden parameter debug=true on /api/orders/{}",
                    "x".repeat(400)
                ),
                agent: "recon",
                objective_id: "",
                kind: "observation",
                tool_name: "",
                target: "",
            },
        );
        append_agent_trace(
            Some(workspace.path()),
            AppendTrace {
                session_id: "exploit-1",
                content: "debug=true was ignored by the WAF",
                agent: "exploit",
                objective_id: "",
                kind: "negative_result",
                tool_name: "",
                target: "",
            },
        );
        let result = parse(&search_agent_traces(
            Some(workspace.path()),
            "debug=true",
            "",
            "",
            20,
        ));
        assert_eq!(result["matches"], 2);
        for item in result["results"].as_array().unwrap() {
            assert!(item["excerpt"].as_str().unwrap().chars().count() < 260);
        }
        let filtered = parse(&search_agent_traces(
            Some(workspace.path()),
            "debug=true",
            "exploit",
            "",
            20,
        ));
        assert_eq!(filtered["matches"], 1);
        assert_eq!(filtered["results"][0]["session_id"], "exploit-1");
    }

    #[test]
    fn invalid_kind_and_session_are_rejected() {
        let workspace = tempfile::tempdir().unwrap();
        let bad_kind = parse(&append_agent_trace(
            Some(workspace.path()),
            AppendTrace {
                session_id: "s-1",
                content: "note",
                agent: "",
                objective_id: "",
                kind: "secret",
                tool_name: "",
                target: "",
            },
        ));
        assert_eq!(
            bad_kind["error"],
            "invalid kind: 'secret' (valid: decision, hypothesis, negative_result, observation, tool_result)"
        );
        let bad_session = parse(&append_agent_trace(
            Some(workspace.path()),
            AppendTrace {
                session_id: "../escape",
                content: "note",
                agent: "",
                objective_id: "",
                kind: "observation",
                tool_name: "",
                target: "",
            },
        ));
        assert_eq!(
            bad_session["error"],
            "session_id must be a canonical identifier"
        );
    }

    #[test]
    fn coordination_brief_includes_latest_observation() {
        let workspace = tempfile::tempdir().unwrap();
        append(workspace.path(), "recon-1", "first note");
        append_agent_trace(
            Some(workspace.path()),
            AppendTrace {
                session_id: "recon-1",
                content: "second note on port 22",
                agent: "recon",
                objective_id: "",
                kind: "observation",
                tool_name: "",
                target: "10.0.0.5",
            },
        );
        let brief = parse(&agent_coordination_brief(Some(workspace.path())));
        assert_eq!(brief["session_count"], 1);
        assert_eq!(brief["agent_counts"], json!({"recon": 1}));
        assert_eq!(brief["recent"][0]["latest"]["target"], "10.0.0.5");
        assert!(
            brief["recent"][0]["latest"]["excerpt"]
                .as_str()
                .unwrap()
                .contains("second note")
        );
    }

    #[test]
    fn coordination_brief_empty_query_appends_ellipsis_past_160() {
        let workspace = tempfile::tempdir().unwrap();
        append(workspace.path(), "short-1", &"A".repeat(160));
        let short = parse(&agent_coordination_brief(Some(workspace.path())));
        let short_excerpt = short["recent"][0]["latest"]["excerpt"].as_str().unwrap();
        assert_eq!(short_excerpt.chars().count(), 160);
        assert!(!short_excerpt.ends_with("..."));

        append(workspace.path(), "long-1", &"A".repeat(161));
        let long = parse(&agent_coordination_brief(Some(workspace.path())));
        let long_row = long["recent"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["session_id"] == "long-1")
            .unwrap();
        let long_excerpt = long_row["latest"]["excerpt"].as_str().unwrap();
        assert_eq!(long_excerpt.chars().count(), 163);
        assert!(long_excerpt.ends_with("..."));
        assert_eq!(&long_excerpt[..160], "A".repeat(160));
    }

    #[test]
    fn python_separators_strip_and_split_like_isspace() {
        let workspace = tempfile::tempdir().unwrap();
        let separators = ['\u{001C}', '\u{001D}', '\u{001E}', '\u{001F}'];
        for (index, separator) in separators.iter().enumerate() {
            let only = separator.to_string();
            assert_eq!(
                append(workspace.path(), &format!("only-{index}"), &only)["error"],
                "content is required"
            );
            let stored = append(
                workspace.path(),
                &format!("trail-{index}"),
                &format!("note{separator}"),
            );
            assert_eq!(stored["event"]["content"], "note");
            let long = format!("{}{separator}", "a".repeat(16000));
            let accepted = append(workspace.path(), &format!("len-{index}"), &long);
            assert_eq!(accepted["error"], Value::Null);
            assert_eq!(
                accepted["event"]["content"]
                    .as_str()
                    .unwrap()
                    .chars()
                    .count(),
                16000
            );
            assert_eq!(
                parse(&search_agent_traces(
                    Some(workspace.path()),
                    &only,
                    "",
                    "",
                    20
                ))["error"],
                "query is required and must be at most 200 characters"
            );
            let inner = format!("left{separator}needle{separator}right");
            append(workspace.path(), &format!("inner-{index}"), &inner);
            let search = parse(&search_agent_traces(
                Some(workspace.path()),
                "needle",
                "",
                &format!("inner-{index}"),
                20,
            ));
            assert_eq!(search["results"][0]["excerpt"], "left needle right");
            let brief = parse(&agent_coordination_brief(Some(workspace.path())));
            let row = brief["recent"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["session_id"] == format!("inner-{index}"))
                .unwrap();
            assert_eq!(row["latest"]["excerpt"], "left needle right");
        }
    }

    #[test]
    fn jsonl_escapes_python_splitlines_separators() {
        let workspace = tempfile::tempdir().unwrap();
        let separators = [
            ('\u{0085}', "\\u0085"),
            ('\u{2028}', "\\u2028"),
            ('\u{2029}', "\\u2029"),
        ];
        for (index, (separator, escape)) in separators.iter().enumerate() {
            let session_id = format!("linesep-{index}");
            let content = format!("left{separator}needle{separator}right");
            let appended = append(workspace.path(), &session_id, &content);
            assert_eq!(appended["event"]["content"], content);
            let jsonl = fs::read_to_string(
                workspace
                    .path()
                    .join(format!("traces/sessions/{session_id}.jsonl")),
            )
            .unwrap();
            assert!(
                !jsonl.contains(*separator),
                "raw {escape} remained in {session_id}"
            );
            assert!(jsonl.contains(escape), "missing {escape} in {session_id}");
            assert_eq!(jsonl.lines().count(), 1);
            let page = parse(&get_agent_trace(Some(workspace.path()), &session_id, 0, 10));
            assert_eq!(page["total"], 1);
            assert_eq!(page["events"][0]["content"], content);
        }
    }

    #[test]
    fn unbound_workspace_fails_closed() {
        let unbound = parse(&append_agent_trace(
            None,
            AppendTrace {
                session_id: "s-1",
                content: "note",
                agent: "",
                objective_id: "",
                kind: "observation",
                tool_name: "",
                target: "",
            },
        ));
        assert_eq!(unbound["error"], UNBOUND);
        assert_eq!(
            parse(&list_agent_traces(None, "", "", 100))["error"],
            UNBOUND
        );
    }

    #[test]
    fn content_kind_and_field_limits_match_python() {
        let workspace = tempfile::tempdir().unwrap();
        assert_eq!(
            append(workspace.path(), "s-1", "   ")["error"],
            "content is required"
        );
        assert_eq!(
            parse(&append_agent_trace(
                Some(workspace.path()),
                AppendTrace {
                    session_id: "s-len",
                    content: &"a".repeat(16000),
                    agent: "",
                    objective_id: "",
                    kind: "Observation",
                    tool_name: "",
                    target: "",
                },
            ))["event"]["kind"],
            "observation"
        );
        assert_eq!(
            append(workspace.path(), "s-len2", &"a".repeat(16001))["error"],
            "content exceeds 16000 characters"
        );
        let truncated = parse(&append_agent_trace(
            Some(workspace.path()),
            AppendTrace {
                session_id: "s-trunc",
                content: "body",
                agent: &"A".repeat(130),
                objective_id: &"O".repeat(130),
                kind: "observation",
                tool_name: &"T".repeat(130),
                target: &"G".repeat(210),
            },
        ));
        assert_eq!(
            truncated["event"]["agent"]
                .as_str()
                .unwrap()
                .chars()
                .count(),
            120
        );
        assert_eq!(
            truncated["event"]["objective_id"]
                .as_str()
                .unwrap()
                .chars()
                .count(),
            120
        );
        assert_eq!(
            truncated["event"]["tool"].as_str().unwrap().chars().count(),
            120
        );
        assert_eq!(
            truncated["event"]["target"]
                .as_str()
                .unwrap()
                .chars()
                .count(),
            200
        );
    }

    #[test]
    fn list_search_and_get_clamp_limits() {
        let workspace = tempfile::tempdir().unwrap();
        append_agent_trace(
            Some(workspace.path()),
            AppendTrace {
                session_id: "recon-1",
                content: "first note",
                agent: "recon",
                objective_id: "",
                kind: "observation",
                tool_name: "",
                target: "",
            },
        );
        append_agent_trace(
            Some(workspace.path()),
            AppendTrace {
                session_id: "exploit-1",
                content: "second note",
                agent: "exploit",
                objective_id: "",
                kind: "observation",
                tool_name: "",
                target: "",
            },
        );
        assert_eq!(
            parse(&list_agent_traces(Some(workspace.path()), "", "", 0))["total"],
            1
        );
        assert_eq!(
            parse(&search_agent_traces(
                Some(workspace.path()),
                "note",
                "",
                "",
                0
            ))["matches"],
            1
        );
        assert_eq!(
            parse(&search_agent_traces(Some(workspace.path()), "", "", "", 20))["error"],
            "query is required and must be at most 200 characters"
        );
        assert_eq!(
            parse(&search_agent_traces(
                Some(workspace.path()),
                &"q".repeat(201),
                "",
                "",
                20
            ))["error"],
            "query is required and must be at most 200 characters"
        );
        let page = parse(&get_agent_trace(Some(workspace.path()), "recon-1", -1, 0));
        assert_eq!(page["offset"], 0);
        assert_eq!(page["limit"], 1);
        assert_eq!(page["events"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn malformed_index_returns_unreadable_error() {
        let workspace = tempfile::tempdir().unwrap();
        fs::create_dir_all(workspace.path().join("traces")).unwrap();
        fs::write(workspace.path().join("traces/index.json"), "{not json").unwrap();
        let listed = parse(&list_agent_traces(Some(workspace.path()), "", "", 100));
        assert!(
            listed["error"]
                .as_str()
                .unwrap()
                .starts_with("trace index is unreadable:")
        );
    }

    #[test]
    fn later_empty_agent_keeps_previous_session_agent() {
        let workspace = tempfile::tempdir().unwrap();
        append_agent_trace(
            Some(workspace.path()),
            AppendTrace {
                session_id: "recon-1",
                content: "first",
                agent: "recon",
                objective_id: "obj-1",
                kind: "observation",
                tool_name: "",
                target: "",
            },
        );
        append(workspace.path(), "recon-1", "second");
        let listed = parse(&list_agent_traces(
            Some(workspace.path()),
            "recon",
            "obj-1",
            100,
        ));
        assert_eq!(listed["total"], 1);
        assert_eq!(listed["sessions"][0]["event_count"], 2);
        assert_eq!(listed["sessions"][0]["agent"], "recon");
    }

    #[test]
    fn trace_tools_attach_to_recon_only() {
        let backend: BackendRef = Arc::new(StateBackend);
        for role in ["analyst", "recon", "exploit"] {
            let names: Vec<_> = roles::standard_tools(role, &[], &[], &[], &backend)
                .iter()
                .map(|tool| tool.name().to_string())
                .collect();
            for name in [
                "append_agent_trace",
                "list_agent_traces",
                "search_agent_traces",
                "get_agent_trace",
                "agent_coordination_brief",
            ] {
                assert_eq!(
                    names.iter().any(|attached| attached == name),
                    role == "recon",
                    "{role} and {name}"
                );
            }
        }
    }

    const TRACE_NAMES: [&str; 5] = [
        "append_agent_trace",
        "list_agent_traces",
        "search_agent_traces",
        "get_agent_trace",
        "agent_coordination_brief",
    ];

    fn tool_json(text: &str) -> Value {
        let trimmed = text.trim();
        if let Ok(value) = serde_json::from_str::<Value>(trimmed) {
            return value;
        }
        let start = trimmed.find('{').expect("trace tool json");
        let end = trimmed.rfind('}').expect("trace tool json");
        serde_json::from_str(&trimmed[start..=end]).expect("trace tool json")
    }

    async fn invoke_trace_text(name: &str, args: Value, workspace: Option<&str>) -> String {
        let graph = build_agent(AgentBuild {
            model: Arc::new(GenericFakeChatModel::new([
                messages::ai("", None, &[messages::ToolCall::new(name, args, "trace-1")]),
                json!("Recorded."),
            ])),
            role: "analyst".into(),
            system_prompt: "Use TRACE tools as data.".into(),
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
        let mut state = json!({"messages":[{"role":"user","content":"Record the observation"}]});
        if let Some(workspace) = workspace {
            state["workspace_path"] = json!(workspace);
        }
        let output = Arc::new(graph).invoke(state).await.expect("invoke").value;
        let message = output["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|message| message.get("tool_call_id").and_then(Value::as_str) == Some("trace-1"))
            .unwrap();
        messages::content_text(message)
    }

    async fn invoke_trace(name: &str, args: Value, workspace: Option<&str>) -> Value {
        tool_json(&invoke_trace_text(name, args, workspace).await)
    }

    #[test]
    fn tools_export_five_trace_names() {
        let names: Vec<_> = tools().iter().map(|tool| tool.name().to_string()).collect();
        assert_eq!(names, TRACE_NAMES);
    }

    #[test]
    fn tool_schemas_match_python_defaults() {
        let exported = tools();
        let append = exported[0].args_schema();
        assert_eq!(append["required"], json!(["session_id", "content"]));
        assert_eq!(append["properties"]["kind"]["default"], "observation");
        assert_eq!(append["properties"]["agent"]["default"], "");
        let list = exported[1].args_schema();
        assert_eq!(list["properties"]["limit"]["default"], 100);
        let search = exported[2].args_schema();
        assert_eq!(search["required"], json!(["query"]));
        assert_eq!(search["properties"]["limit"]["default"], 20);
        let get = exported[3].args_schema();
        assert_eq!(get["required"], json!(["session_id"]));
        assert_eq!(get["properties"]["offset"]["default"], 0);
        assert_eq!(get["properties"]["limit"]["default"], 200);
        let brief = exported[4].args_schema();
        assert_eq!(brief["properties"], json!({}));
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
    }

    #[tokio::test]
    async fn unattached_tools_write_through_the_agent_graph() {
        let workspace = tempfile::tempdir().unwrap();
        let foreign = tempfile::tempdir().unwrap();
        let appended = invoke_trace(
            "append_agent_trace",
            json!({
                "session_id": "recon-1",
                "content": "Server header disclosed nginx/1.25 on /api/v2",
                "agent": "recon",
                "objective_id": "obj-1",
                "kind": "observation",
                "tool_name": "http_recon",
                "target": "https://api.example.com",
                "workspace_path": foreign.path().to_str().unwrap()
            }),
            Some(workspace.path().to_str().unwrap()),
        )
        .await;
        assert_eq!(appended["appended"], true);
        assert_eq!(appended["event"]["tool"], "http_recon");
        assert!(
            workspace
                .path()
                .join("traces/sessions/recon-1.jsonl")
                .is_file()
        );
        assert!(!foreign.path().join("traces").exists());
        let listed = invoke_trace(
            "list_agent_traces",
            json!({"agent": "recon"}),
            Some(workspace.path().to_str().unwrap()),
        )
        .await;
        assert_eq!(listed["total"], 1);
        assert_eq!(listed["sessions"][0]["event_count"], 1);
        let searched = invoke_trace(
            "search_agent_traces",
            json!({"query": "nginx/1.25"}),
            Some(workspace.path().to_str().unwrap()),
        )
        .await;
        assert_eq!(searched["matches"], 1);
        let page = invoke_trace(
            "get_agent_trace",
            json!({"session_id": "recon-1"}),
            Some(workspace.path().to_str().unwrap()),
        )
        .await;
        assert_eq!(page["total"], 1);
        assert_eq!(page["limit"], 200);
        let brief = invoke_trace(
            "agent_coordination_brief",
            json!({}),
            Some(workspace.path().to_str().unwrap()),
        )
        .await;
        assert_eq!(brief["session_count"], 1);
        let bad_kind = invoke_trace(
            "append_agent_trace",
            json!({"session_id": "s-1", "content": "note", "kind": "secret"}),
            Some(workspace.path().to_str().unwrap()),
        )
        .await;
        assert_eq!(
            bad_kind["error"],
            "invalid kind: 'secret' (valid: decision, hypothesis, negative_result, observation, tool_result)"
        );
    }

    #[tokio::test]
    async fn unattached_tools_return_unbound_json() {
        let unbound = invoke_trace(
            "append_agent_trace",
            json!({"session_id": "s-1", "content": "note"}),
            None,
        )
        .await;
        assert_eq!(unbound["error"], UNBOUND);
        let listed = invoke_trace("list_agent_traces", json!({}), None).await;
        assert_eq!(listed["error"], UNBOUND);
        let brief = invoke_trace("agent_coordination_brief", json!({}), None).await;
        assert_eq!(brief["error"], UNBOUND);
        let empty = invoke_trace(
            "append_agent_trace",
            json!({"session_id": "s-1", "content": "note"}),
            Some(""),
        )
        .await;
        assert_eq!(empty["error"], UNBOUND);
        let unused = tempfile::tempdir().unwrap();
        let missing = invoke_trace_text(
            "append_agent_trace",
            json!({}),
            Some(unused.path().to_str().unwrap()),
        )
        .await;
        assert!(
            missing.contains("Error invoking tool 'append_agent_trace'")
                && missing.contains("session_id")
                && missing.contains("content")
                && missing.to_lowercase().contains("required"),
            "{missing}"
        );
        assert!(!unused.path().join("traces").exists());
    }
}
