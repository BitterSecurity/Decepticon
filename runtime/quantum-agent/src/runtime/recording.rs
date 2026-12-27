//! Records every model and tool call of a run to a JSONL file, and serves the
//! recorded answers again for the same requests.
//!
//! A request is found again by the hash of its canonical form: sorted keys,
//! without ids and times.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use quantum_agent_harness::agents::{Fut, Middleware, ModelCall, ModelResult, Next};
use quantum_agent_harness::prelude::{Fail, messages};
use quantum_agent_harness::quantum_agent_llm::tool::ToolOutput;
use quantum_agent_harness::quantum_agent_llm::tool_node::{
    ToolCallRequest, ToolCallWrapper, ToolExecute,
};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::python_file::{os_fail, python_path, read_text};
use crate::python_json::{dumps_ascii, json_value};
use crate::python_object::{Py, codec};
use crate::python_tool::{python_error, strip, truthy};

const RECORD_PATH: &str = "DECEPTICON_RUNTIME__RECORD_PATH";
const REPLAY_PATH: &str = "DECEPTICON_RUNTIME__REPLAY_PATH";
const VOLATILE: [&str; 5] = ["id", "run_id", "thread_id", "timestamp", "created_at"];
const MODEL_CALL: &str = "model_call";
const TOOL_CALL: &str = "tool_call";

/// `value` without the fields that differ between otherwise equal runs.
pub fn canonicalize(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut entries: Vec<_> = map
                .iter()
                .filter(|(key, _)| !VOLATILE.contains(&key.as_str()))
                .collect();
            entries.sort_by_key(|(key, _)| *key);
            entries
                .into_iter()
                .map(|(key, item)| (key.clone(), canonicalize(item)))
                .collect::<Map<_, _>>()
                .into()
        }
        Value::Array(items) => items.iter().map(canonicalize).collect(),
        other => other.clone(),
    }
}

/// The hash under which a request is recorded.
pub fn hash_request(request: &Value) -> String {
    let encoded = codec::one_line_sorted(&Py::from(&canonicalize(request)));
    format!("sha256:{:x}", Sha256::digest(encoded))
}

/// `message[name]`, or the default if the message has no such field.
fn field(message: &Value, name: &str, default: Value) -> Value {
    message.get(name).cloned().unwrap_or(default)
}

/// `message[name] or default`.
fn filled(message: &Value, name: &str, default: Value) -> Value {
    message
        .get(name)
        .filter(|value| truthy(value))
        .cloned()
        .unwrap_or(default)
}

pub fn serialize_messages(history: &[Value]) -> Value {
    let one = |message: &Value| {
        let mut entry = json!({
            "type": field(message, "type", json!("")),
            "content": field(message, "content", json!("")),
        });
        for name in ["name", "tool_call_id", "tool_calls", "additional_kwargs"] {
            if let Some(value) = message.get(name).filter(|value| truthy(value)) {
                entry[name] = value.clone();
            }
        }
        entry
    };
    history.iter().map(one).collect()
}

fn model_request(
    model: &str,
    system: Option<&Value>,
    history: &[Value],
    tools: &[String],
) -> Value {
    json!({
        "model": model,
        "system": system.map_or(json!(""), |system| field(system, "content", json!(""))),
        "messages": serialize_messages(history),
        "tools": tools,
    })
}

pub fn serialize_model_request(request: &ModelCall) -> Value {
    let tools: Vec<_> = request
        .tools
        .iter()
        .map(|tool| tool.name().to_owned())
        .collect();
    let model = request.model_info.name.as_deref().unwrap_or_default();
    model_request(model, request.system.as_ref(), &request.messages, &tools)
}

fn tool_request(tool: Option<&str>, args: &Value) -> Value {
    let args = if truthy(args) {
        args.clone()
    } else {
        json!({})
    };
    json!({"tool": tool.unwrap_or_default(), "args": args})
}

pub fn serialize_tool_request(request: &ToolCallRequest) -> Value {
    let tool = request.tool.as_ref().map(|tool| tool.name());
    tool_request(tool, &request.tool_call.args)
}

pub fn serialize_ai_response(message: &Value) -> Value {
    json!({
        "type": field(message, "type", json!("ai")),
        "content": field(message, "content", json!("")),
        "tool_calls": filled(message, "tool_calls", json!([])),
        "usage_metadata": filled(message, "usage_metadata", json!({})),
        "additional_kwargs": filled(message, "additional_kwargs", json!({})),
    })
}

/// A tool message always has these fields in Python, so a missing one is `null`.
pub fn serialize_tool_response(message: &Value) -> Value {
    json!({
        "type": "tool",
        "content": field(message, "content", json!("")),
        "tool_call_id": field(message, "tool_call_id", json!("")),
        "name": message.get("name"),
        "status": field(message, "status", json!("success")),
        "artifact": message.get("artifact"),
    })
}

fn tool_output(output: &ToolOutput) -> Value {
    match output {
        ToolOutput::Message(message) => serialize_tool_response(message),
        _ => json!({"type": "command"}),
    }
}

/// An append-only JSONL file. Every entry gets the next `seq`, counted from 0
/// for each opened sink.
pub struct Sink {
    state: Mutex<(Option<File>, u64)>,
    path: PathBuf,
}

/// Opens `path` for appending recorded calls.
pub fn open_record(path: &str) -> Result<Sink, Fail> {
    let path = python_path(path);
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent).map_err(|error| os_fail(&error, parent))?;
    }
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|error| os_fail(&error, &path))?;
    Ok(Sink {
        state: Mutex::new((Some(file), 0)),
        path,
    })
}

impl Sink {
    /// Appends one entry, which must be an object.
    pub fn write(&self, mut entry: Value) -> Result<(), Fail> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let (file, seq) = &mut *state;
        entry["seq"] = json!(*seq);
        *seq += 1;
        let file = file
            .as_mut()
            .ok_or_else(|| python_error("ValueError", "I/O operation on closed file."))?;
        file.write_all(format!("{}\n", dumps_ascii(&entry)).as_bytes())
            .map_err(|error| os_fail(&error, &self.path))
    }

    pub fn close(&self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.0 = None;
    }

    fn record(&self, kind: &str, request: Value, response: Value) -> Result<(), Fail> {
        self.write(json!({
            "kind": kind,
            "req_hash": hash_request(&request),
            "request": request,
            "response": response,
        }))
    }
}

/// How many different calls a recording holds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Stats {
    pub model_calls: usize,
    pub tool_calls: usize,
}

/// A recording, by request hash. The last entry for a hash counts.
#[derive(Debug)]
pub struct Replay {
    models: HashMap<String, Value>,
    tools: HashMap<String, Value>,
}

/// Reads the recording at `path`. Lines that are not JSON are skipped.
pub fn open_replay(path: &str) -> Result<Replay, Fail> {
    let path = python_path(path);
    if !path.exists() {
        let message = format!("replay file not found: {}", path.display());
        return Err(python_error("FileNotFoundError", message));
    }
    let mut replay = Replay {
        models: HashMap::new(),
        tools: HashMap::new(),
    };
    for line in read_text(&path)?.split('\n') {
        let line = strip(line);
        if line.is_empty() {
            continue;
        }
        match codec::loads(line) {
            Ok(entry) => replay.add(entry)?,
            Err(error) if codec::is_decode_error(&error) => {
                eprintln!("malformed replay line skipped in {}", path.display());
            }
            Err(error) => return Err(error),
        }
    }
    Ok(replay)
}

impl Replay {
    fn add(&mut self, entry: Py) -> Result<(), Fail> {
        let kind = entry.get("kind")?.cloned().unwrap_or(Py::None);
        let hash = entry.get("req_hash")?.cloned().unwrap_or(Py::None);
        if !kind.truthy() || !hash.truthy() {
            return Ok(());
        }
        let calls = match kind.as_str() {
            Some(MODEL_CALL) => &mut self.models,
            Some(TOOL_CALL) => &mut self.tools,
            _ => return Ok(()),
        };
        calls.insert(hash.hash_key()?, json_value(entry));
        Ok(())
    }

    pub fn lookup_model(&self, req_hash: &str) -> Option<&Value> {
        self.models.get(&format!("s:{req_hash}"))
    }

    pub fn lookup_tool(&self, req_hash: &str) -> Option<&Value> {
        self.tools.get(&format!("s:{req_hash}"))
    }

    pub fn stats(&self) -> Stats {
        Stats {
            model_calls: self.models.len(),
            tool_calls: self.tools.len(),
        }
    }
}

/// The failure for a request that the recording does not hold.
pub fn replay_mismatch(kind: &str, req_hash: &str, available_hashes: usize) -> Fail {
    let start: String = req_hash.chars().take(16).collect();
    python_error(
        "ReplayMismatchError",
        format!("replay miss: kind={kind} req_hash={start}… ({available_hashes} hashes recorded)"),
    )
}

/// `path`, or the variable's value, unless both are empty.
fn configured(path: Option<&str>, variable: &str) -> Option<String> {
    path.map(str::to_owned)
        .filter(|path| !path.is_empty())
        .or_else(|| std::env::var(variable).ok())
        .filter(|path| !path.is_empty())
}

/// Writes every model and tool call to a JSONL file. Place it last in the
/// stack, so that it sees the requests as they reach the model.
pub struct RecordingMiddleware {
    sink: Option<Arc<Sink>>,
}

impl RecordingMiddleware {
    /// Records to `path`, or to `$DECEPTICON_RUNTIME__RECORD_PATH`. Without
    /// either it only passes calls on.
    pub fn new(path: Option<&str>) -> Result<Self, Fail> {
        let sink = configured(path, RECORD_PATH)
            .map(|path| open_record(&path).map(Arc::new))
            .transpose()?;
        Ok(Self { sink })
    }

    pub fn close(&self) {
        if let Some(sink) = &self.sink {
            sink.close();
        }
    }
}

impl Middleware for RecordingMiddleware {
    fn name(&self) -> String {
        "RecordingMiddleware".into()
    }

    fn has_wrap_model_call(&self) -> bool {
        true
    }

    fn wrap_model_call<'a>(
        &'a self,
        req: ModelCall,
        next: Next<'a>,
    ) -> Fut<'a, Result<ModelResult, Fail>> {
        Box::pin(async move {
            let Some(sink) = &self.sink else {
                return next.run(req).await;
            };
            let request = serialize_model_request(&req);
            let response = next.run(req).await?;
            // Python reads the fields of an AI message off the model response
            // that holds the message. It has none of them, so the recorded
            // answer of an agent's model call is always empty.
            sink.record(MODEL_CALL, request, serialize_ai_response(&Value::Null))?;
            Ok(response)
        })
    }

    fn tool_wrapper(&self) -> Option<ToolCallWrapper> {
        let sink = self.sink.clone()?;
        Some(Arc::new(
            move |request: ToolCallRequest, execute: ToolExecute| {
                let sink = sink.clone();
                Box::pin(async move {
                    let recorded = serialize_tool_request(&request);
                    let output = execute(request).await?;
                    sink.record(TOOL_CALL, recorded, tool_output(&output))?;
                    Ok(output)
                })
            },
        ))
    }
}

/// Serves recorded answers and does not run the model or the tool for them.
pub struct ReplayMiddleware {
    replay: Option<Arc<Replay>>,
    strict: bool,
}

impl ReplayMiddleware {
    /// Replays `path`, or `$DECEPTICON_RUNTIME__REPLAY_PATH`. Without either it
    /// only passes calls on. A request that is not recorded fails if `strict`,
    /// and runs otherwise.
    pub fn new(path: Option<&str>, strict: bool) -> Result<Self, Fail> {
        let replay = configured(path, REPLAY_PATH)
            .map(|path| open_replay(&path).map(Arc::new))
            .transpose()?;
        Ok(Self { replay, strict })
    }

    pub fn is_strict(&self) -> bool {
        self.strict
    }
}

/// The recorded entry for `request`; `None` means: run the call.
fn recorded<'a>(
    replay: &'a Replay,
    strict: bool,
    kind: &str,
    request: &Value,
) -> Result<Option<&'a Value>, Fail> {
    let hash = hash_request(request);
    let (entry, available) = match kind {
        MODEL_CALL => (replay.lookup_model(&hash), replay.models.len()),
        _ => (replay.lookup_tool(&hash), replay.tools.len()),
    };
    if entry.is_none() && strict {
        return Err(replay_mismatch(kind, &hash, available));
    }
    Ok(entry)
}

/// The AI message of a recorded model call.
pub fn model_response(entry: &Value) -> Value {
    let payload = filled(entry, "response", json!({}));
    let mut message = messages::ai(field(&payload, "content", json!("")), None, &[]);
    for name in ["tool_calls", "additional_kwargs", "usage_metadata"] {
        if let Some(value) = payload.get(name).filter(|value| truthy(value)) {
            message[name] = value.clone();
        }
    }
    for call in message
        .get_mut("tool_calls")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
    {
        if let Some(call) = call.as_object_mut() {
            call.insert("type".into(), json!("tool_call"));
        }
    }
    message
}

/// The tool message of a recorded tool call.
pub fn tool_response(entry: &Value) -> Value {
    let payload = filled(entry, "response", json!({}));
    let id = filled(&payload, "tool_call_id", json!(""));
    let name = filled(&payload, "name", json!(""));
    let mut message = messages::tool(
        field(&payload, "content", json!("")),
        id.as_str().unwrap_or_default(),
        Some(name.as_str().unwrap_or_default()),
    );
    message["status"] = filled(&payload, "status", json!("success"));
    if let Some(artifact) = payload.get("artifact").filter(|value| !value.is_null()) {
        message["artifact"] = artifact.clone();
    }
    message
}

impl Middleware for ReplayMiddleware {
    fn name(&self) -> String {
        "ReplayMiddleware".into()
    }

    fn has_wrap_model_call(&self) -> bool {
        true
    }

    fn wrap_model_call<'a>(
        &'a self,
        req: ModelCall,
        next: Next<'a>,
    ) -> Fut<'a, Result<ModelResult, Fail>> {
        Box::pin(async move {
            let Some(replay) = &self.replay else {
                return next.run(req).await;
            };
            let request = serialize_model_request(&req);
            match recorded(replay, self.strict, MODEL_CALL, &request)? {
                None => next.run(req).await,
                Some(entry) => Ok(ModelResult {
                    messages: vec![model_response(entry)],
                    ..ModelResult::default()
                }),
            }
        })
    }

    fn tool_wrapper(&self) -> Option<ToolCallWrapper> {
        let replay = self.replay.clone()?;
        let strict = self.strict;
        Some(Arc::new(
            move |request: ToolCallRequest, execute: ToolExecute| {
                let replay = replay.clone();
                Box::pin(async move {
                    let wanted = serialize_tool_request(&request);
                    match recorded(&replay, strict, TOOL_CALL, &wanted)? {
                        None => execute(request).await,
                        Some(entry) => Ok(ToolOutput::Message(tool_response(entry))),
                    }
                })
            },
        ))
    }
}

#[cfg(test)]
#[path = "recording_tests.rs"]
mod tests;
