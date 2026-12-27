//! Shared pieces for tools ported from Python functions that keep their state
//! as JSON files in the engagement workspace.

use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use quantum_agent_harness::quantum_agent_llm::tool::ToolRuntime;
use serde_json::{Map, Value, json};

use crate::python_file::decode_utf8;
use crate::python_json::loads;

/// Nesting that the hand-written JSON parsers accept. They recurse, and a stack
/// overflow would end the whole process instead of failing one call.
pub(crate) const MAX_JSON_DEPTH: usize = 500;

pub(crate) const UNBOUND: &str = "no engagement workspace is bound to this tool call; the run state carries workspace_path and EngagementContextMiddleware binds it per call";

/// One tool body: name, bound workspace, model arguments.
pub(crate) type ToolBody = fn(&str, Option<&Path>, &Map<String, Value>) -> Result<String, Fail>;

/// Builds a tool whose parameters are `(name, default)`. The default decides the
/// JSON type; no default means a required string.
pub(crate) fn python_tool(
    name: &'static str,
    description: &str,
    parameters: &[(&str, Option<Value>)],
    body: ToolBody,
) -> ToolRef {
    tool_with_schema(name, description, parameters_schema(parameters), body)
}

/// The argument schema for `(name, default)` parameters.
pub(crate) fn parameters_schema(parameters: &[(&str, Option<Value>)]) -> Value {
    let mut properties = Map::new();
    let mut required = Vec::new();
    for (parameter, default) in parameters {
        let kind = match default {
            Some(Value::Bool(_)) => "boolean",
            Some(Value::Number(number)) if number.is_f64() => "number",
            Some(Value::Number(_)) => "integer",
            _ => "string",
        };
        let mut property = json!({"type": kind});
        match default {
            Some(default) => property["default"] = default.clone(),
            None => required.push(*parameter),
        }
        properties.insert((*parameter).into(), property);
    }
    let mut schema = json!({"type": "object", "properties": properties});
    if !required.is_empty() {
        schema["required"] = json!(required);
    }
    schema
}

/// Builds a tool from a full argument schema.
pub(crate) fn tool_with_schema(
    name: &'static str,
    description: &str,
    schema: Value,
    body: ToolBody,
) -> ToolRef {
    tool_fn(
        name,
        description,
        schema,
        move |args, runtime: ToolRuntime| async move {
            let workspace = runtime
                .state
                .get("workspace_path")
                .and_then(Value::as_str)
                .filter(|path| !path.is_empty())
                .map(Path::new);
            body(name, workspace, &args).map(Value::String)
        },
    )
    .into_ref()
}

pub(crate) fn text_arg<'a>(args: &'a Map<String, Value>, name: &str, default: &'a str) -> &'a str {
    args.get(name).and_then(Value::as_str).unwrap_or(default)
}

pub(crate) fn pretty(value: &Value) -> String {
    format!("{value:#}")
}

pub(crate) fn error_json(message: impl AsRef<str>) -> String {
    pretty(&json!({"error": message.as_ref()}))
}

pub(crate) fn python_error(kind: &'static str, message: impl Into<String>) -> Fail {
    Fail::Py(kind, message.into())
}

pub(crate) fn os_error(error: std::io::Error) -> Fail {
    python_error("OSError", error.to_string())
}

/// The object behind a Python `value.get(...)`, which fails on any other type.
pub(crate) fn object(value: &Value) -> Result<&Map<String, Value>, Fail> {
    value.as_object().ok_or_else(|| {
        python_error(
            "AttributeError",
            format!("'{}' object has no attribute 'get'", type_name(value)),
        )
    })
}

/// Python `map[key]`.
pub(crate) fn item<'a>(map: &'a Map<String, Value>, key: &str) -> Result<&'a Value, Fail> {
    map.get(key)
        .ok_or_else(|| python_error("KeyError", format!("'{key}'")))
}

/// The elements of a Python list; a missing value counts as an empty list.
pub(crate) fn list(value: Option<&Value>) -> Result<&[Value], Fail> {
    match value {
        None => Ok(&[]),
        Some(Value::Array(items)) => Ok(items),
        Some(other) => Err(python_error(
            "TypeError",
            format!("expected a list, found '{}'", type_name(other)),
        )),
    }
}

pub(crate) fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(number) if number.is_f64() => "float",
        Value::Number(_) => "int",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

pub(crate) fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64() != Some(0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// Python `str.strip()`, which also strips the ASCII separators 0x1c to 0x1f.
pub(crate) fn strip(text: &str) -> &str {
    text.trim_matches(|ch: char| ch.is_whitespace() || matches!(ch, '\u{1c}'..='\u{1f}'))
}

pub(crate) fn now_seconds() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_secs_f64())
}

/// Python `json.loads(path.read_text("utf-8"))` guarded by
/// `except (OSError, JSONDecodeError)`: those give `None`, invalid UTF-8 fails.
pub(crate) fn read_json(path: &Path) -> Result<Option<Value>, Fail> {
    let Ok(bytes) = fs::read(path) else {
        return Ok(None);
    };
    Ok(loads(decode_utf8(&bytes)?).ok())
}

#[cfg(test)]
pub(crate) mod parity {
    //! Replays tool calls recorded from the Python tools.

    use super::*;
    use crate::{AgentBuild, build_agent};
    use quantum_agent_harness::prelude::{
        BackendRef, GenericFakeChatModel, ModelInfo, StateBackend, messages,
    };
    use std::collections::BTreeMap;
    use std::sync::Arc;

    const TIME_KEYS: [&str; 7] = [
        "acknowledged_at",
        "added_at",
        "completed_at",
        "completed_at_iso",
        "created_at",
        "timestamp",
        "updated_at",
    ];

    /// Hides generated ids, times and the workspace path, as the recorder does.
    fn mask(value: &mut Value, workspace: &str) {
        match value {
            Value::Object(map) => {
                for (key, item) in map.iter_mut() {
                    if TIME_KEYS.contains(&key.as_str()) {
                        *item = json!("<time>");
                    } else {
                        mask(item, workspace);
                        if key == "depends_on"
                            && let Some(items) = item.as_array_mut()
                        {
                            items.sort_by_key(ToString::to_string);
                        }
                    }
                }
            }
            Value::Array(items) => items.iter_mut().for_each(|item| mask(item, workspace)),
            Value::String(text) => {
                let hex = |id: &str| id.len() == 12 && id.bytes().all(|b| b.is_ascii_hexdigit());
                if hex(text) {
                    *text = "<id>".into();
                } else if let Some((head, tail)) = text.split_once("(id=")
                    && tail.get(..12).is_some_and(hex)
                {
                    *text = format!("{head}(id=<id>{}", &tail[12..]);
                } else {
                    if text.starts_with(workspace) {
                        *text = text.replace('\\', "/");
                    }
                    *text = text.replace(workspace, "<workspace>");
                }
            }
            _ => {}
        }
    }

    fn written_files(root: &Path, dir: &Path, files: &mut BTreeMap<String, Value>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                written_files(root, &path, files);
                continue;
            }
            let name = path.strip_prefix(root).unwrap().to_str().unwrap();
            let text = fs::read_to_string(&path).unwrap();
            let content = if name.ends_with(".jsonl") {
                Value::Array(
                    text.lines()
                        .map(|line| serde_json::from_str(line).unwrap_or(json!(line)))
                        .collect(),
                )
            } else {
                serde_json::from_str(&text).unwrap_or(Value::String(text))
            };
            files.insert(name.replace('\\', "/"), content);
        }
    }

    /// The JSON form of a Python call's result, as `tests/rust_units.py` records it.
    pub(crate) fn outcome(result: Result<Value, Fail>) -> Value {
        match result {
            Ok(value) => json!({"returns": value}),
            Err(Fail::Py(kind, message)) => json!({"raises": kind, "message": message}),
            Err(other) => panic!("not a Python error: {other:?}"),
        }
    }

    /// Runs every recorded call of a fixture through `run`, which gives its [`outcome`].
    pub(crate) fn assert_units(fixture: &str, run: impl Fn(&str, &Value) -> Value) {
        let recorded = read_fixture(fixture);
        for (name, calls) in recorded["units"].as_object().unwrap() {
            for (index, call) in calls.as_array().unwrap().iter().enumerate() {
                let (actual, args) = (run(name, &call["args"]), &call["args"]);
                assert_eq!(actual, call["expected"], "{name} {index}: {args}");
            }
        }
    }

    /// Checks the specs and replays every case that `fixture` has for `tools`.
    /// Reads recorded calls. `tests/rust_fixtures.py` splits fake tokens in
    /// them, so that secret scanners do not take them for real ones.
    pub(crate) fn read_fixture(text: &str) -> Value {
        serde_json::from_str(&text.replace("<cut>", "")).unwrap()
    }

    pub(crate) fn assert_matches(fixture: &str, tools: &[ToolRef], body: ToolBody) {
        let recorded = read_fixture(fixture);
        assert_specs_match(&recorded, tools);
        for tool in tools.iter().map(|tool| tool.name()) {
            let cases: Vec<_> = recorded["cases"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|case| case["tool"] == tool)
                .collect();
            assert!(!cases.is_empty(), "no recorded case for {tool}");
            for case in cases {
                let name = &case["name"];
                let workspace = tempfile::tempdir().unwrap();
                let root = workspace.path();
                for (file, text) in case["files"].as_object().unwrap() {
                    let path = root.join(file);
                    fs::create_dir_all(path.parent().unwrap()).unwrap();
                    fs::write(path, text.as_str().unwrap()).unwrap();
                }
                let result = body(tool, Some(root), case["args"].as_object().unwrap());
                let mut actual = json!({});
                match result {
                    Ok(text) => {
                        actual["output"] =
                            serde_json::from_str(&text).unwrap_or(Value::String(text));
                    }
                    Err(Fail::Py(kind, _)) => actual["raises"] = json!(kind),
                    Err(other) => panic!("{name}: {other:?}"),
                }
                let mut files = BTreeMap::new();
                written_files(root, root, &mut files);
                actual["files_after"] = json!(files);
                mask(&mut actual, root.to_str().unwrap());
                assert_eq!(actual, case["expected"], "{tool}: {name}");
            }
        }
    }

    pub(crate) fn assert_specs_match(recorded: &Value, tools: &[ToolRef]) {
        for tool in tools {
            let expected = &recorded["specs"][tool.name()];
            assert_eq!(
                tool.description(),
                expected["description"],
                "{}",
                tool.name()
            );
            let schema = tool.args_schema();
            assert_eq!(
                schema["properties"],
                expected["properties"],
                "{}",
                tool.name()
            );
            assert_eq!(schema["required"], expected["required"], "{}", tool.name());
        }
    }

    /// Runs one call through a real agent graph and returns the tool message text.
    pub(crate) async fn invoke_in_graph(
        tools: Vec<ToolRef>,
        name: &str,
        args: Value,
        workspace: Option<&Path>,
    ) -> String {
        let state = workspace.map(|path| json!({"workspace_path": path.to_str().unwrap()}));
        invoke_with_state(tools, name, args, state.unwrap_or_else(|| json!({}))).await
    }

    /// The same with these keys added to the run state.
    pub(crate) async fn invoke_with_state(
        tools: Vec<ToolRef>,
        name: &str,
        args: Value,
        extra: Value,
    ) -> String {
        let graph = build_agent(AgentBuild {
            model: Arc::new(GenericFakeChatModel::new([
                messages::ai("", None, &[messages::ToolCall::new(name, args, "call-1")]),
                json!("Done."),
            ])),
            role: "analyst".into(),
            system_prompt: "Use the tool.".into(),
            backend: Arc::new(StateBackend) as BackendRef,
            subagents: vec![],
            tools,
            model_info: ModelInfo::default(),
            step_budget: None,
            budget: None,
            sandbox_notification: None,
            model_override: None,
            run_controls: None,
        })
        .expect("graph");
        let mut state = json!({"messages":[{"role":"user","content":"go"}]});
        for (key, value) in extra.as_object().unwrap() {
            state[key] = value.clone();
        }
        let output = Arc::new(graph).invoke(state).await.expect("invoke").value;
        let message = output["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|message| message["tool_call_id"] == "call-1")
            .expect("tool message");
        messages::content_text(message)
    }
}
