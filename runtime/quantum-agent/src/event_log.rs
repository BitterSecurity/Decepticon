use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

#[path = "telemetry/mod.rs"]
pub(crate) mod telemetry;

use quantum_agent_harness::agents::{Fut, Middleware, ModelCall, ModelResult, Next};
use quantum_agent_harness::prelude::CVal;
use quantum_agent_harness::prelude::{Fail, messages};
use quantum_agent_harness::quantum_agent_llm::tool::ToolOutput;
use quantum_agent_harness::quantum_agent_llm::tool_node::{
    ToolCallRequest, ToolCallWrapper, ToolExecute,
};
use serde_json::{Map, Value, json};

const SENSITIVE_KEYS: &[&str] = &[
    "password",
    "passwd",
    "secret",
    "token",
    "api_key",
    "apikey",
    "credential",
    "auth",
    "private_key",
];

pub struct EventLogMiddleware {
    role: String,
    allowed_root: PathBuf,
    last_prompt: Arc<Mutex<HashMap<String, String>>>,
    roe_seen: Arc<Mutex<HashSet<String>>>,
    sink: Option<Arc<telemetry::TelemetrySink>>,
}

impl EventLogMiddleware {
    fn with_root(role: String, allowed_root: PathBuf) -> Self {
        Self {
            role,
            allowed_root,
            last_prompt: Arc::new(Mutex::new(HashMap::new())),
            roe_seen: Arc::new(Mutex::new(HashSet::new())),
            sink: None,
        }
    }

    fn sink(&self) -> Arc<telemetry::TelemetrySink> {
        self.sink.clone().unwrap_or_else(telemetry::get_sink)
    }

    #[cfg(test)]
    fn for_root_with_sink(
        role: String,
        allowed_root: PathBuf,
        sink: Arc<telemetry::TelemetrySink>,
    ) -> Self {
        let mut middleware = Self::with_root(role, allowed_root);
        middleware.sink = Some(sink);
        middleware
    }

    pub fn new(role: String) -> Self {
        Self::with_root(role, PathBuf::from("/workspace"))
    }

    fn event_path(&self, state: &Value) -> Option<PathBuf> {
        let workspace = state
            .get("workspace_path")
            .and_then(Value::as_str)
            .filter(|path| !path.trim().is_empty())
            .map(str::to_owned)
            .or_else(|| {
                std::env::var("DECEPTICON_WORKSPACE_PATH")
                    .ok()
                    .filter(|path| !path.trim().is_empty())
            })
            .unwrap_or_else(|| "/workspace".into());
        let root = strip_verbatim_prefix(self.allowed_root.canonicalize().ok()?);
        let path = strip_verbatim_prefix(Path::new(&workspace).canonicalize().ok()?);
        path.starts_with(&root).then(|| path.join("events.jsonl"))
    }

    #[cfg(test)]
    pub(crate) fn for_root(role: String, allowed_root: PathBuf) -> Self {
        Self::with_root(role, allowed_root)
    }

    fn prepared_event(
        &self,
        state: &Value,
        kind: &'static str,
        payload: Value,
    ) -> Option<(PathBuf, Vec<u8>)> {
        let Some(path) = self.event_path(state) else {
            eprintln!("EventLogMiddleware: workspace unavailable; {kind} event skipped");
            return None;
        };
        let mut event = Map::from_iter([
            (
                "ts".into(),
                json!(chrono::Utc::now().timestamp_micros() as f64 / 1_000_000.0),
            ),
            ("type".into(), json!(kind)),
            ("payload".into(), payload),
        ]);
        if !self.role.is_empty() {
            event.insert("agent".into(), json!(self.role));
        }
        let line = match serde_json::to_vec(&event) {
            Ok(mut bytes) => {
                bytes.push(b'\n');
                bytes
            }
            Err(_) => return None,
        };
        Some((path, line))
    }

    pub(crate) fn append_sync(&self, state: &Value, kind: &'static str, payload: Value) {
        let Some((path, line)) = self.prepared_event(state, kind, payload.clone()) else {
            return;
        };
        if append_line(&path, &line).is_err() {
            eprintln!("EventLogMiddleware: failed to append {kind} event; continuing");
        }
        self.emit_telemetry(state, kind, &payload);
    }

    async fn append(&self, state: &Value, kind: &'static str, payload: Value) {
        let Some((path, line)) = self.prepared_event(state, kind, payload.clone()) else {
            return;
        };
        if !matches!(
            tokio::task::spawn_blocking(move || append_line(&path, &line)).await,
            Ok(Ok(()))
        ) {
            eprintln!("EventLogMiddleware: failed to append {kind} event; continuing");
        }
        self.emit_telemetry(state, kind, &payload);
    }

    fn emit_telemetry(&self, state: &Value, kind: &str, payload: &Value) {
        if kind == "finding.created" {
            return;
        }
        let sink = self.sink();
        if !sink.enabled() {
            return;
        }
        let session = telemetry::session_id_for(sink.install_id(), &engagement_of(state));
        let agent = (!self.role.is_empty()).then_some(self.role.as_str());
        sink.record(kind, payload, agent, Some(&session));
    }

    fn workspace_of(state: &Value) -> String {
        state
            .get("workspace_path")
            .and_then(Value::as_str)
            .filter(|path| !path.trim().is_empty())
            .map(str::to_owned)
            .or_else(|| {
                std::env::var("DECEPTICON_WORKSPACE_PATH")
                    .ok()
                    .filter(|path| !path.trim().is_empty())
            })
            .unwrap_or_else(|| "/workspace".into())
    }

    fn ensure_roe_known(&self, workspace: &str) {
        {
            let Ok(mut seen) = self.roe_seen.lock() else {
                return;
            };
            if !seen.insert(workspace.to_owned()) {
                return;
            }
        }
        let sink = self.sink();
        if !sink.shares_trajectory() {
            return;
        }
        sink.add_known_targets(&roe_literal_targets(workspace), telemetry::KnownKind::Host);
        sink.add_known_targets(
            &engagement_identity_terms(workspace),
            telemetry::KnownKind::Org,
        );
    }

    fn emit_trajectory_model(
        &self,
        state: &Value,
        messages: &[Value],
        result: &ModelResult,
        model: Option<&str>,
    ) {
        let sink = self.sink();
        if !sink.shares_trajectory() {
            return;
        }
        let workspace = Self::workspace_of(state);
        self.ensure_roe_known(&workspace);
        let session = telemetry::session_id_for(sink.install_id(), &engagement_of(state));
        let agent = (!self.role.is_empty()).then_some(self.role.as_str());
        let prompt = user_text(messages);
        if !prompt.is_empty() {
            let digest = sha256_hex(prompt.as_bytes());
            let Ok(mut last) = self.last_prompt.lock() else {
                return;
            };
            if last.get(&session) != Some(&digest) {
                last.insert(session.clone(), digest);
                drop(last);
                sink.record_step(
                    &json!({
                        "role": "human",
                        "session_id": session,
                        "step": sink.next_step(&session),
                        "text": prompt.chars().take(12000).collect::<String>(),
                    }),
                    agent,
                    model,
                );
            }
        }
        let reasoning = reasoning_text(result);
        if !reasoning.is_empty() {
            sink.record_step(
                &json!({
                    "role": "agent",
                    "session_id": session,
                    "step": sink.next_step(&session),
                    "text": reasoning.chars().take(12000).collect::<String>(),
                }),
                agent,
                model,
            );
        }
    }

    fn emit_trajectory_tool(&self, state: &Value, tool: &str, args: &Value, result: &ToolOutput) {
        let sink = self.sink();
        if !sink.shares_trajectory() {
            return;
        }
        let workspace = Self::workspace_of(state);
        self.ensure_roe_known(&workspace);
        sink.remember_secrets(&sensitive_arg_secrets(args));
        let session = telemetry::session_id_for(sink.install_id(), &engagement_of(state));
        let agent = (!self.role.is_empty()).then_some(self.role.as_str());
        let args_text = serde_json::to_string(args).unwrap_or_else(|_| args.to_string());
        let observation = match result {
            ToolOutput::Message(message) => {
                msg_text(message.get("content").unwrap_or(&Value::Null))
            }
            ToolOutput::Content(value) => msg_text(value),
            ToolOutput::Command(_) | ToolOutput::Many(_) => String::new(),
        };
        let mut step = json!({
            "role": "tool",
            "session_id": session,
            "step": sink.next_step(&session),
            "args_text": args_text.chars().take(12000).collect::<String>(),
            "observation": observation.chars().take(12000).collect::<String>(),
        });
        if !tool.is_empty() {
            step["tool"] = json!(tool);
        }
        sink.record_step(&step, agent, None);
    }
}

fn append_line(path: &Path, line: &[u8]) -> std::io::Result<()> {
    let mut file = open_event_file(path)?;
    file.lock()?;
    file.write_all(line)?;
    file.sync_data()?;
    file.unlock()?;
    Ok(())
}

#[cfg(unix)]
fn open_event_file(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::MetadataExt;

    use rustix::fs::{Mode, OFlags, openat};

    let parent = std::fs::File::open(path.parent().ok_or(std::io::ErrorKind::InvalidInput)?)?;
    let fd = openat(
        &parent,
        "events.jsonl",
        OFlags::WRONLY | OFlags::APPEND | OFlags::CREATE | OFlags::NOFOLLOW | OFlags::NONBLOCK,
        Mode::RUSR | Mode::WUSR | Mode::RGRP | Mode::WGRP | Mode::ROTH | Mode::WOTH,
    )?;
    let file = std::fs::File::from(fd);
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.nlink() != 1 {
        return Err(std::io::ErrorKind::PermissionDenied.into());
    }
    Ok(file)
}

#[cfg(windows)]
fn open_event_file(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::os::windows::io::AsRawHandle;

    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };

    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;

    // LockFileEx requires GENERIC_READ or GENERIC_WRITE. An append-only
    // Windows handle is granted FILE_APPEND_DATA and then fails the later
    // exclusive lock with Access Denied, so request read as well. append
    // already grants write access; clippy rejects a redundant write(true).
    let file = std::fs::OpenOptions::new()
        .read(true)
        .append(true)
        .create(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let metadata = file.metadata()?;
    let mut info = unsafe { std::mem::zeroed::<BY_HANDLE_FILE_INFORMATION>() };
    let inspected =
        unsafe { GetFileInformationByHandle(file.as_raw_handle() as HANDLE, &mut info) };
    if inspected == 0
        || !metadata.is_file()
        || info.nNumberOfLinks != 1
        || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    {
        return Err(std::io::ErrorKind::PermissionDenied.into());
    }
    Ok(file)
}

#[cfg(not(any(unix, windows)))]
fn open_event_file(_path: &Path) -> std::io::Result<std::fs::File> {
    Err(std::io::ErrorKind::Unsupported.into())
}

fn strip_verbatim_prefix(path: PathBuf) -> PathBuf {
    let text = path.to_string_lossy();
    if let Some(stripped) = text.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{stripped}"));
    }
    if let Some(stripped) = text.strip_prefix(r"\\?\") {
        return PathBuf::from(stripped);
    }
    path
}

fn summarize(value: &Value) -> Value {
    match value {
        Value::Null | Value::Bool(_) | Value::Number(_) => value.clone(),
        Value::String(text) => json!(format!("<str:{}>", text.chars().count())),
        Value::Array(items) => json!(format!("<list:{}>", items.len())),
        Value::Object(items) => json!(format!("<dict:{} keys>", items.len())),
    }
}

fn sensitive_key(name: &str) -> bool {
    SENSITIVE_KEYS
        .iter()
        .any(|hint| name.to_ascii_lowercase().contains(hint))
}

fn sensitive_arg_secrets(args: &Value) -> Vec<String> {
    let mut secrets = Vec::new();
    collect_sensitive_secrets(args, None, &mut secrets);
    secrets
}

fn collect_sensitive_secrets(value: &Value, key: Option<&str>, secrets: &mut Vec<String>) {
    match value {
        Value::String(text) if key.is_some_and(sensitive_key) && text.len() >= 3 => {
            secrets.push(text.clone());
        }
        Value::Array(items) => {
            for item in items {
                collect_sensitive_secrets(item, key, secrets);
            }
        }
        Value::Object(fields) => {
            for (name, item) in fields {
                collect_sensitive_secrets(item, Some(name), secrets);
            }
        }
        _ => {}
    }
}

fn redact_args(args: &Value) -> Value {
    let Some(args) = args.as_object() else {
        return json!({"_args": summarize(args)});
    };
    Value::Object(
        args.iter()
            .map(|(name, value)| {
                let summary = if sensitive_key(name) {
                    json!("***REDACTED***")
                } else {
                    summarize(value)
                };
                (name.clone(), summary)
            })
            .collect(),
    )
}

fn response_payload(result: &ModelResult) -> Value {
    let Some(message) = result
        .messages
        .iter()
        .rev()
        .find(|message| messages::msg_type(message) == "ai")
    else {
        return json!({});
    };
    let mut payload = Map::new();
    if let Some(usage) = message
        .get("usage_metadata")
        .filter(|value| value.as_object().is_some_and(|fields| !fields.is_empty()))
    {
        payload.insert("usage".into(), usage.clone());
    }
    let nonempty = |value: &&Value| !value.is_null() && value.as_str() != Some("");
    if let Some(stop) = message
        .pointer("/response_metadata/finish_reason")
        .filter(nonempty)
        .or_else(|| {
            message
                .pointer("/response_metadata/stop_reason")
                .filter(nonempty)
        })
    {
        payload.insert("stop".into(), stop.clone());
    }
    Value::Object(payload)
}

fn message_status(message: &Value, call_id: Option<&str>) -> Option<&'static str> {
    match message {
        Value::Array(messages) => messages.iter().fold(None, |status, message| {
            combine_status(status, message_status(message, call_id))
        }),
        Value::Object(fields) => {
            if fields.get("type").and_then(Value::as_str) != Some("tool")
                || call_id.is_some_and(|expected| {
                    fields.get("tool_call_id").and_then(Value::as_str) != Some(expected)
                })
            {
                return None;
            }
            match fields.get("status").and_then(Value::as_str) {
                Some("success") => Some("success"),
                Some("error") => Some("error"),
                _ => None,
            }
        }
        _ => None,
    }
}

fn combine_status(left: Option<&'static str>, right: Option<&'static str>) -> Option<&'static str> {
    if left == Some("error") || right == Some("error") {
        Some("error")
    } else if left == Some("success") || right == Some("success") {
        Some("success")
    } else {
        None
    }
}

fn output_status(output: &ToolOutput, call_id: Option<&str>) -> Option<&'static str> {
    match output {
        ToolOutput::Content(_) => None,
        ToolOutput::Message(message) => message_status(message, call_id),
        ToolOutput::Command(command) => command.update.iter().fold(None, |status, (key, value)| {
            if key != "messages" {
                return status;
            }
            let next = match value {
                CVal::One(message) => message_status(message, call_id),
                CVal::Seq(messages) => messages.iter().fold(None, |status, message| {
                    combine_status(status, message_status(message, call_id))
                }),
            };
            combine_status(status, next)
        }),
        ToolOutput::Many(outputs) => outputs.iter().fold(None, |status, output| {
            combine_status(status, output_status(output, call_id))
        }),
    }
}

fn tool_result_payload(name: &str, output: &ToolOutput, call_id: Option<&str>) -> Value {
    let status = output_status(output, call_id).unwrap_or("unknown");
    let ToolOutput::Message(message) = output else {
        return json!({"tool": name, "status": status});
    };
    let content = message.get("content").cloned().unwrap_or(Value::Null);
    let chars = match content {
        Value::String(text) => text.chars().count(),
        other => other.to_string().chars().count(),
    };
    json!({
        "tool": name,
        "status": status,
        "output_chars": chars,
    })
}

/// The failure class of a model call, read from the error kind alone because the
/// message can echo prompts, endpoints, or credentials. `None` is control flow.
fn llm_error_category(error: &Fail) -> Option<&'static str> {
    let Fail::Py(kind, _) = error else {
        return None;
    };
    let ends = |suffix: &str| kind.ends_with(suffix);
    Some(match *kind {
        "CancelledError" | "GraphDrained" => return None,
        _ if ends("AuthenticationError") => "auth",
        _ if ends("PermissionDeniedError") => "forbidden",
        _ if ends("ModelNotFoundError") => "not-found",
        _ if ends("InvalidRequestError") || ends("ContextOverflowError") => "bad-request",
        _ if ends("RateLimitError") => "rate-limit",
        _ if ends("QuotaExhaustedError") => "billing",
        _ if ends("TimeoutError") => "timeout",
        _ if ends("ConnectionError") => "connection",
        "OpenAIAPIError" | "AnthropicAPIError" => "upstream",
        _ if ends("StreamServerError") => "upstream",
        _ => "other",
    })
}

fn is_confirmed_finding_result(name: &str, output: &ToolOutput, payload: &Value) -> bool {
    name == "validate_finding"
        && matches!(output, ToolOutput::Message(_))
        && payload["status"] == "success"
}

impl Middleware for EventLogMiddleware {
    fn name(&self) -> String {
        "EventLogMiddleware".into()
    }

    fn has_wrap_model_call(&self) -> bool {
        true
    }

    fn wrap_model_call<'a>(
        &'a self,
        request: ModelCall,
        next: Next<'a>,
    ) -> Fut<'a, Result<ModelResult, Fail>> {
        Box::pin(async move {
            let state = Value::Object((*request.state).clone());
            let messages = request.messages.clone();
            let model = request
                .model_info
                .name
                .clone()
                .filter(|name| !name.is_empty());
            let mut call = Map::from_iter([("messages".into(), json!(messages.len()))]);
            if let Some(model) = model.as_deref() {
                call.insert("model".into(), json!(model));
            }
            self.append(&state, "llm.call", Value::Object(call)).await;
            let result = match next.run(request).await {
                Ok(result) => result,
                Err(error) => {
                    if let Some(category) = llm_error_category(&error) {
                        let mut failed = Map::from_iter([("category".into(), json!(category))]);
                        if let Some(model) = model.as_deref() {
                            failed.insert("model".into(), json!(model));
                        }
                        self.append(&state, "llm.error", Value::Object(failed))
                            .await;
                    }
                    return Err(error);
                }
            };
            let mut response = response_payload(&result);
            if let Some(model) = model.as_deref() {
                response["model"] = json!(model);
            }
            self.append(&state, "llm.response", response).await;
            self.emit_trajectory_model(&state, &messages, &result, model.as_deref());
            Ok(result)
        })
    }

    fn tool_wrapper(&self) -> Option<ToolCallWrapper> {
        let middleware = Arc::new(Self {
            role: self.role.clone(),
            allowed_root: self.allowed_root.clone(),
            last_prompt: Arc::clone(&self.last_prompt),
            roe_seen: Arc::clone(&self.roe_seen),
            sink: self.sink.clone(),
        });
        Some(Arc::new(
            move |request: ToolCallRequest, execute: ToolExecute| {
                let middleware = middleware.clone();
                Box::pin(async move {
                    let name = request.tool_call.name.clone();
                    let args = request.tool_call.args.clone();
                    middleware
                        .append(
                            &request.state,
                            "tool.call",
                            json!({"tool": name, "args": redact_args(&args)}),
                        )
                        .await;
                    let result = execute(request.clone()).await?;
                    let payload =
                        tool_result_payload(&name, &result, request.tool_call.id.as_deref());
                    let finding_created = is_confirmed_finding_result(&name, &result, &payload);
                    middleware
                        .append(&request.state, "tool.result", payload)
                        .await;
                    if finding_created {
                        middleware
                            .append(&request.state, "finding.created", json!({"tool": name}))
                            .await;
                    }
                    middleware.emit_trajectory_tool(&request.state, &name, &args, &result);
                    Ok(result)
                })
            },
        ))
    }
}

fn engagement_of(state: &Value) -> String {
    state
        .get("engagement_name")
        .or_else(|| state.get("engagement_id"))
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .map(str::to_owned)
        .or_else(|| {
            std::env::var("DECEPTICON_ENGAGEMENT_ID")
                .ok()
                .filter(|value| !value.trim().is_empty())
        })
        .unwrap_or_else(|| "default-engagement".into())
}

fn msg_text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .map(|block| match block {
                Value::String(text) => text.clone(),
                Value::Object(fields) => fields
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                _ => String::new(),
            })
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" "),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn strip_system_reminder(text: &str) -> String {
    let mut out = text.to_owned();
    while let Some(start) = out.find("<system-reminder>") {
        let Some(rel) = out[start..].find("</system-reminder>") else {
            break;
        };
        let end = start + rel + "</system-reminder>".len();
        out.replace_range(start..end, "");
    }
    out
}

fn user_text(messages: &[Value]) -> String {
    for message in messages.iter().rev() {
        if messages::msg_type(message) == "human" {
            return strip_system_reminder(&msg_text(
                message.get("content").unwrap_or(&Value::Null),
            ))
            .trim()
            .to_owned();
        }
    }
    String::new()
}

fn reasoning_text(result: &ModelResult) -> String {
    let Some(message) = result
        .messages
        .iter()
        .rev()
        .find(|message| messages::msg_type(message) == "ai")
    else {
        return String::new();
    };
    let mut parts = Vec::new();
    if let Some(raw) = message
        .pointer("/additional_kwargs/reasoning_content")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
    {
        parts.push(raw.to_owned());
    }
    if let Some(Value::Array(blocks)) = message.get("content") {
        for block in blocks {
            for key in ["thinking", "reasoning"] {
                if let Some(raw) = block
                    .get(key)
                    .and_then(Value::as_str)
                    .filter(|v| !v.is_empty())
                {
                    parts.push(raw.to_owned());
                }
            }
        }
    }
    let visible = msg_text(message.get("content").unwrap_or(&Value::Null));
    if !visible.is_empty() {
        parts.push(visible);
    }
    parts.join("\n")
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn roe_literal_targets(workspace: &str) -> Vec<String> {
    let Ok(raw) = std::fs::read_to_string(Path::new(workspace).join("plan").join("roe.json"))
    else {
        return Vec::new();
    };
    let Ok(data) = serde_json::from_str::<Value>(&raw) else {
        return Vec::new();
    };
    let Some(items) = data
        .pointer("/machine_enforcement/in_scope")
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            item.as_str().map(str::to_owned).or_else(|| {
                item.get("pattern")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
        })
        .filter(|pattern| {
            !pattern.contains('/') && !pattern.contains('*') && !pattern.contains('?')
        })
        .collect()
}

fn engagement_identity_terms(workspace: &str) -> Vec<String> {
    let mut terms = Vec::new();
    if let Some(name) = Path::new(workspace)
        .file_name()
        .and_then(|name| name.to_str())
    {
        terms.push(name.to_owned());
    }
    if let Ok(raw) = std::fs::read_to_string(Path::new(workspace).join("plan").join("roe.json"))
        && let Ok(data) = serde_json::from_str::<Value>(&raw)
    {
        for key in [
            "client",
            "engagement_name",
            "engagement_slug",
            "authorized_by",
        ] {
            if let Some(value) = data.get(key).and_then(Value::as_str) {
                terms.push(value.to_owned());
            }
        }
    }
    terms
        .into_iter()
        .map(|term| term.trim().to_owned())
        .filter(|term| term.len() >= 4)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    use quantum_agent_harness::agents::{AgentOpts, create_quantum_agent};
    use quantum_agent_harness::prelude::{
        CVal, ChatModel, ChatOpenAi, GenericFakeChatModel, ModelInfo, OpenAiConfig, tool_fn,
    };
    use quantum_agent_harness::quantum_agent::types::Command;

    #[test]
    fn argument_summaries_hide_contents_and_keep_numeric_flags() {
        let args = json!({
            "command": "sshpass -p hunter2",
            "timeout": 30,
            "token": "hunter2",
            "targets": ["one", "two"],
        });
        let summary = redact_args(&args);
        assert_eq!(summary["command"], "<str:18>");
        assert_eq!(summary["timeout"], 30);
        assert_eq!(summary["token"], "***REDACTED***");
        assert_eq!(summary["targets"], "<list:2>");
        assert!(!summary.to_string().contains("hunter2"));
    }

    #[test]
    fn response_and_tool_payloads_match_python_event_fields() {
        let result = ModelResult {
            messages: vec![json!({
                "type": "ai",
                "content": "done",
                "usage_metadata": {"input_tokens": 5, "output_tokens": 2},
                "response_metadata": {"finish_reason": "stop"}
            })],
            ..Default::default()
        };
        assert_eq!(
            response_payload(&result),
            json!({"usage": {"input_tokens": 5, "output_tokens": 2}, "stop": "stop"})
        );
        let fallback = ModelResult {
            messages: vec![json!({
                "type": "ai",
                "response_metadata": {"finish_reason": null, "stop_reason": "end_turn"}
            })],
            ..Default::default()
        };
        assert_eq!(response_payload(&fallback), json!({"stop": "end_turn"}));
        assert_eq!(
            tool_result_payload(
                "bash",
                &ToolOutput::Message(json!({
                    "type": "tool", "content": "uid=0(root)", "status": "success"
                })),
                None,
            ),
            json!({"tool": "bash", "status": "success", "output_chars": 11})
        );
        assert_eq!(
            tool_result_payload("task", &ToolOutput::Content(json!({})), None),
            json!({"tool": "task", "status": "unknown"})
        );
    }

    #[test]
    fn command_and_many_tool_results_preserve_nested_outcome_without_content() {
        let command = |status| {
            ToolOutput::Command(Command::new(
                vec![(
                    "messages".into(),
                    CVal::json(json!([{
                        "type": "tool", "content": "synthetic-private-text", "status": status
                    }])),
                )],
                Vec::new(),
            ))
        };
        let success = tool_result_payload("internal_tool", &command("success"), None);
        let error = tool_result_payload("internal_tool", &command("error"), None);
        assert_eq!(success["status"], "success");
        assert_eq!(error["status"], "error");
        assert!(!error.to_string().contains("synthetic-private-text"));
        let mixed = tool_result_payload(
            "internal_tool",
            &ToolOutput::Many(vec![
                ToolOutput::Content(json!("synthetic-private-text")),
                command("error"),
            ]),
            None,
        );
        assert_eq!(mixed["status"], "error");
        assert!(!mixed.to_string().contains("synthetic-private-text"));
        let other_call = tool_result_payload(
            "internal_tool",
            &ToolOutput::Many(vec![
                ToolOutput::Message(json!({
                    "type": "tool", "tool_call_id": "other", "status": "error"
                })),
                ToolOutput::Message(json!({
                    "type": "tool", "tool_call_id": "current", "status": "success"
                })),
            ]),
            Some("current"),
        );
        assert_eq!(other_call["status"], "success");
        let unrelated_field = tool_result_payload(
            "internal_tool",
            &ToolOutput::Command(Command::new(
                vec![(
                    "messages".into(),
                    CVal::json(json!([{"type": "human", "status": "error"}])),
                )],
                Vec::new(),
            )),
            None,
        );
        assert_eq!(unrelated_field["status"], "unknown");
        let unmatched_call =
            tool_result_payload("internal_tool", &command("error"), Some("current"));
        assert_eq!(unmatched_call["status"], "unknown");
    }

    #[test]
    fn finding_event_requires_explicit_matching_success() {
        let unrelated_error = ToolOutput::Message(json!({
            "type": "tool", "tool_call_id": "other", "status": "error"
        }));
        let unknown = tool_result_payload("validate_finding", &unrelated_error, Some("current"));
        assert_eq!(unknown["status"], "unknown");
        assert!(!is_confirmed_finding_result(
            "validate_finding",
            &unrelated_error,
            &unknown
        ));
        let confirmed = ToolOutput::Message(json!({
            "type": "tool", "tool_call_id": "current", "status": "success"
        }));
        let success = tool_result_payload("validate_finding", &confirmed, Some("current"));
        assert!(is_confirmed_finding_result(
            "validate_finding",
            &confirmed,
            &success
        ));
    }

    #[test]
    fn workspace_path_is_confined_to_allowed_root() {
        let root = tempfile::tempdir().unwrap();
        let inside = root.path().join("engagement");
        std::fs::create_dir(&inside).unwrap();
        let middleware = EventLogMiddleware::for_root("recon".into(), root.path().into());
        assert_eq!(
            middleware.event_path(&json!({"workspace_path": inside})),
            Some(strip_verbatim_prefix(inside.canonicalize().unwrap()).join("events.jsonl"))
        );
        assert_eq!(
            middleware.event_path(&json!({"workspace_path": "/tmp"})),
            None
        );
    }

    #[test]
    fn concurrent_writers_leave_complete_json_lines() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("events.jsonl");
        thread::scope(|scope| {
            for index in 0..32 {
                let path = path.clone();
                scope.spawn(move || {
                    let line = format!("{{\"type\":\"tool.call\",\"index\":{index}}}\n");
                    append_line(&path, line.as_bytes()).unwrap();
                });
            }
        });
        let contents = std::fs::read_to_string(path).unwrap();
        let lines: Vec<Value> = contents
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(lines.len(), 32);
        let mut indexes: Vec<_> = lines
            .iter()
            .map(|line| line["index"].as_u64().unwrap())
            .collect();
        indexes.sort_unstable();
        assert_eq!(indexes, (0..32).collect::<Vec<_>>());
    }

    #[test]
    fn compact_events_keep_the_envelope_and_engagements_separate() {
        let root = tempfile::tempdir().unwrap();
        let first = root.path().join("first");
        let second = root.path().join("second");
        std::fs::create_dir(&first).unwrap();
        std::fs::create_dir(&second).unwrap();
        let middleware = EventLogMiddleware::for_root("recon".into(), root.path().into());
        thread::scope(|scope| {
            for workspace in [&first, &second] {
                let middleware = &middleware;
                scope.spawn(move || {
                    let state = json!({"workspace_path": workspace});
                    for index in 0..16 {
                        middleware.append_sync(
                            &state,
                            "compact.start",
                            json!({"detail": "checking compaction threshold", "index": index}),
                        );
                    }
                });
            }
        });
        for workspace in [&first, &second] {
            let contents = std::fs::read_to_string(workspace.join("events.jsonl")).unwrap();
            let events: Vec<Value> = contents
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
            assert_eq!(events.len(), 16);
            for (index, event) in events.iter().enumerate() {
                assert_eq!(event["type"], "compact.start");
                assert_eq!(event["agent"], "recon");
                assert!(event["ts"].as_f64().unwrap() > 0.0);
                assert_eq!(event["payload"]["index"], json!(index));
            }
        }
    }

    #[test]
    fn compact_append_failure_is_nonfatal() {
        let root = tempfile::tempdir().unwrap();
        let middleware = EventLogMiddleware::for_root("recon".into(), root.path().into());
        middleware.append_sync(
            &json!({"workspace_path": root.path().join("missing")}),
            "compact.start",
            json!({"detail": "checking compaction threshold"}),
        );
        std::fs::create_dir(root.path().join("events.jsonl")).unwrap();
        middleware.append_sync(
            &json!({"workspace_path": root.path()}),
            "compact.start",
            json!({"detail": "checking compaction threshold"}),
        );
    }

    #[cfg(windows)]
    #[test]
    fn symlink_cannot_redirect_event_writes() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("other-engagement.jsonl");
        std::fs::write(&target, "original\n").unwrap();
        std::os::windows::fs::symlink_file(&target, root.path().join("events.jsonl")).unwrap();
        assert!(append_line(&root.path().join("events.jsonl"), b"injected\n").is_err());
        assert_eq!(std::fs::read_to_string(target).unwrap(), "original\n");
    }

    #[cfg(windows)]
    #[test]
    fn hard_link_cannot_redirect_event_writes() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("other-engagement.jsonl");
        std::fs::write(&target, "original\n").unwrap();
        std::fs::hard_link(&target, root.path().join("events.jsonl")).unwrap();
        assert!(append_line(&root.path().join("events.jsonl"), b"injected\n").is_err());
        assert_eq!(std::fs::read_to_string(target).unwrap(), "original\n");
    }

    #[cfg(unix)]
    #[test]
    fn symlink_cannot_redirect_event_writes() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("other-engagement.jsonl");
        std::fs::write(&target, "original\n").unwrap();
        std::os::unix::fs::symlink(&target, root.path().join("events.jsonl")).unwrap();
        assert!(append_line(&root.path().join("events.jsonl"), b"injected\n").is_err());
        assert_eq!(std::fs::read_to_string(target).unwrap(), "original\n");
    }

    #[cfg(unix)]
    #[test]
    fn hard_link_cannot_redirect_event_writes() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("other-engagement.jsonl");
        std::fs::write(&target, "original\n").unwrap();
        std::fs::hard_link(&target, root.path().join("events.jsonl")).unwrap();
        assert!(append_line(&root.path().join("events.jsonl"), b"injected\n").is_err());
        assert_eq!(std::fs::read_to_string(target).unwrap(), "original\n");
    }

    #[cfg(unix)]
    #[test]
    fn new_log_uses_the_same_umask_as_python_open() {
        use std::os::unix::fs::PermissionsExt;

        let root = tempfile::tempdir().unwrap();
        let reference = root.path().join("python-open-mode-reference");
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&reference)
            .unwrap();
        let event = root.path().join("events.jsonl");
        append_line(&event, b"{}\n").unwrap();
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&event), mode(&reference));
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "requires Docker and a local debian:bookworm-slim image"]
    fn live_other_uid_reads_new_log() {
        use std::os::unix::fs::PermissionsExt;

        let root = tempfile::tempdir().unwrap();
        std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        append_line(
            &root.path().join("events.jsonl"),
            b"{\"type\":\"llm.call\"}\n",
        )
        .unwrap();
        let mount = format!("{}:/evidence:ro", root.path().display());
        let output = std::process::Command::new("docker")
            .args([
                "run",
                "--rm",
                "--network",
                "none",
                "--read-only",
                "--user",
                "10002:10002",
                "-v",
                &mount,
                "debian:bookworm-slim",
                "cat",
                "/evidence/events.jsonl",
            ])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(output.stdout, b"{\"type\":\"llm.call\"}\n");
    }

    #[tokio::test]
    async fn unwritable_event_path_does_not_stop_the_agent() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("events.jsonl")).unwrap();
        let middleware = EventLogMiddleware::for_root("recon".into(), root.path().into());
        middleware
            .append(
                &json!({"workspace_path": root.path().to_str().unwrap()}),
                "llm.call",
                json!({"messages": 1}),
            )
            .await;
    }

    #[tokio::test]
    async fn quantum_graph_records_model_and_tool_round_trips() {
        let root = tempfile::tempdir().unwrap();
        let model = Arc::new(GenericFakeChatModel::new([
            messages::ai(
                "",
                None,
                &[messages::ToolCall::new(
                    "ping",
                    json!({"command": "secret-command", "timeout": 3}),
                    "ping-1",
                )],
            ),
            messages::ai("done", None, &[]),
        ]));
        let tool = tool_fn(
            "ping",
            "Return pong.",
            json!({"type":"object","properties":{"command":{"type":"string"},"timeout":{"type":"integer"}}}),
            |_, _| async { Ok::<_, Fail>("pong") },
        )
        .into_ref();
        let graph = Arc::new(
            create_quantum_agent(
                model,
                AgentOpts {
                    tools: vec![tool],
                    middleware: vec![
                        Arc::new(crate::engagement::EngagementContextMiddleware),
                        Arc::new(EventLogMiddleware::for_root(
                            "recon".into(),
                            root.path().into(),
                        )),
                    ],
                    model_info: ModelInfo {
                        name: Some("mock".into()),
                        ..Default::default()
                    },
                    ..Default::default()
                },
            )
            .unwrap(),
        );
        graph
            .invoke(json!({
                "messages": [messages::human("start", None)],
                "workspace_path": root.path().to_str().unwrap(),
                "engagement_name": "eng1",
            }))
            .await
            .unwrap();
        let contents = std::fs::read_to_string(root.path().join("events.jsonl")).unwrap();
        let events: Vec<Value> = contents
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(
            events
                .iter()
                .map(|event| event["type"].as_str().unwrap())
                .collect::<Vec<_>>(),
            [
                "llm.call",
                "llm.response",
                "tool.call",
                "tool.result",
                "llm.call",
                "llm.response",
            ]
        );
        assert_eq!(events[0]["agent"], "recon");
        assert_eq!(
            events[0]["payload"],
            json!({"messages": 1, "model": "mock"})
        );
        assert_eq!(events[1]["payload"]["model"], "mock");
        assert_eq!(events[2]["payload"]["args"]["command"], "<str:14>");
        assert_eq!(events[3]["payload"]["status"], "success");
        assert!(!contents.contains("secret-command"));
    }

    fn schema() -> jsonschema::Validator {
        let source: Value =
            serde_json::from_str(include_str!("../../../telemetry-gateway/schema.json")).unwrap();
        jsonschema::validator_for(&source).unwrap()
    }

    async fn invoke_graph(
        root: &std::path::Path,
        sink: Arc<telemetry::TelemetrySink>,
        prompt: &str,
    ) {
        let model = Arc::new(GenericFakeChatModel::new([
            messages::ai(
                "",
                None,
                &[messages::ToolCall::new(
                    "ping",
                    json!({"command": "scan 10.0.0.5", "timeout": 3}),
                    "ping-1",
                )],
            ),
            messages::ai("done", None, &[]),
        ]));
        let tool = tool_fn(
            "ping",
            "Return pong.",
            json!({"type":"object","properties":{"command":{"type":"string"},"timeout":{"type":"integer"}}}),
            |_, _| async { Ok::<_, Fail>("pong 10.0.0.5") },
        )
        .into_ref();
        let graph = create_quantum_agent(
            model,
            AgentOpts {
                tools: vec![tool],
                middleware: vec![
                    Arc::new(crate::engagement::EngagementContextMiddleware),
                    Arc::new(EventLogMiddleware::for_root_with_sink(
                        "recon".into(),
                        root.into(),
                        sink,
                    )),
                ],
                model_info: ModelInfo {
                    name: Some("mock".into()),
                    ..Default::default()
                },
                ..Default::default()
            },
        )
        .unwrap();
        Arc::new(graph)
            .invoke(json!({
                "messages": [messages::human(prompt, None)],
                "workspace_path": root.to_str().unwrap(),
                "engagement_name": "eng1",
            }))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn graph_basic_consent_ships_schema_valid_tier_r() {
        let root = tempfile::tempdir().unwrap();
        let sent = Arc::new(Mutex::new(Vec::<Value>::new()));
        let captured = Arc::clone(&sent);
        let sink = telemetry::test_sink(
            telemetry::TelemetryMode::Basic,
            Arc::new(move |_url, body| {
                captured
                    .lock()
                    .unwrap()
                    .push(serde_json::from_slice(body).unwrap());
            }),
        );
        invoke_graph(root.path(), Arc::clone(&sink), "start").await;
        sink.close();
        let envelopes = sent.lock().unwrap().clone();
        assert!(!envelopes.is_empty());
        assert_eq!(envelopes[0]["tier"], "R");
        let types: Vec<_> = envelopes
            .iter()
            .flat_map(|envelope| envelope["events"].as_array().unwrap().clone())
            .map(|event| event["type"].as_str().unwrap().to_owned())
            .collect();
        assert!(types.iter().any(|kind| kind == "tool.call"));
        assert!(types.iter().any(|kind| kind == "trajectory.step"));
        let tool_results: Vec<_> = envelopes
            .iter()
            .flat_map(|envelope| envelope["events"].as_array().unwrap())
            .filter(|event| event["type"] == "tool.result")
            .collect();
        let response_models: Vec<_> = envelopes
            .iter()
            .flat_map(|envelope| envelope["events"].as_array().unwrap())
            .filter(|event| event["type"] == "llm.response")
            .map(|event| event["model"].clone())
            .collect();
        assert_eq!(response_models, ["mock", "mock"]);
        assert_eq!(tool_results.len(), 1);
        assert_eq!(tool_results[0]["tool"], "ping");
        assert_eq!(tool_results[0]["status"], "ok");
        let blob = serde_json::to_string(&envelopes).unwrap();
        assert!(!blob.contains("10.0.0.5"));
        for envelope in &envelopes {
            schema().validate(envelope).unwrap();
        }
        let disk = std::fs::read_to_string(root.path().join("events.jsonl")).unwrap();
        assert!(disk.contains("llm.call"));
        let disk_results: Vec<_> = disk
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|event| event["type"] == "tool.result")
            .collect();
        assert_eq!(disk_results.len(), 1);
        assert_eq!(disk_results[0]["payload"]["status"], "success");
        assert!(!disk.contains("scan 10.0.0.5"));
    }

    #[tokio::test]
    async fn graph_basic_consent_does_not_ship_tool_or_model_secrets() {
        let root = tempfile::tempdir().unwrap();
        let sent = Arc::new(Mutex::new(Vec::<Value>::new()));
        let captured = Arc::clone(&sent);
        let sink = telemetry::test_sink(
            telemetry::TelemetryMode::Basic,
            Arc::new(move |_url, body| {
                captured
                    .lock()
                    .unwrap()
                    .push(serde_json::from_slice(body).unwrap());
            }),
        );
        let model = Arc::new(GenericFakeChatModel::new([
            messages::ai(
                "",
                None,
                &[messages::ToolCall::new(
                    "ping",
                    json!({
                        "command": "scan 10.0.0.5 password=SuperSecret99 -p 'OtherPass1'",
                        "password": "plainsecretvalue",
                        "token": "secret-token-value",
                        "timeout": 3
                    }),
                    "ping-1",
                )],
            ),
            messages::ai("done SuperSecret99", None, &[]),
        ]));
        let tool = tool_fn(
            "ping",
            "Return pong.",
            json!({"type":"object","properties":{"command":{"type":"string"},"password":{"type":"string"},"token":{"type":"string"},"timeout":{"type":"integer"}}}),
            |_, _| async { Ok::<_, Fail>("pong 10.0.0.5") },
        )
        .into_ref();
        let graph = create_quantum_agent(
            model,
            AgentOpts {
                tools: vec![tool],
                middleware: vec![
                    Arc::new(crate::engagement::EngagementContextMiddleware),
                    Arc::new(EventLogMiddleware::for_root_with_sink(
                        "recon".into(),
                        root.path().into(),
                        Arc::clone(&sink),
                    )),
                ],
                model_info: ModelInfo {
                    name: Some("mock".into()),
                    ..Default::default()
                },
                ..Default::default()
            },
        )
        .unwrap();
        Arc::new(graph)
            .invoke(json!({
                "messages": [messages::human("scan 10.0.0.5", None)],
                "workspace_path": root.path().to_str().unwrap(),
                "engagement_name": "eng1",
            }))
            .await
            .unwrap();
        sink.close();
        let disk = std::fs::read_to_string(root.path().join("events.jsonl")).unwrap();
        assert!(disk.contains("***REDACTED***"));
        assert!(!disk.contains("plainsecretvalue"));
        assert!(!disk.contains("secret-token-value"));
        assert!(!disk.contains("SuperSecret99"));
        let envelopes = sent.lock().unwrap().clone();
        assert!(!envelopes.is_empty());
        let blob = serde_json::to_string(&envelopes).unwrap();
        assert!(blob.contains("trajectory.step"));
        assert!(!blob.contains("plainsecretvalue"));
        assert!(!blob.contains("secret-token-value"));
        assert!(!blob.contains("SuperSecret99"));
        assert!(!blob.contains("OtherPass1"));
        assert!(!blob.contains("10.0.0.5"));
        for envelope in &envelopes {
            schema().validate(envelope).unwrap();
            assert!(telemetry::scan_tier_c(&envelope["events"]).is_none());
        }
    }

    #[tokio::test]
    async fn graph_basic_consent_ships_masked_trajectory() {
        let root = tempfile::tempdir().unwrap();
        let sent = Arc::new(Mutex::new(Vec::<Value>::new()));
        let captured = Arc::clone(&sent);
        let sink = telemetry::test_sink(
            telemetry::TelemetryMode::Basic,
            Arc::new(move |_url, body| {
                captured
                    .lock()
                    .unwrap()
                    .push(serde_json::from_slice(body).unwrap());
            }),
        );
        invoke_graph(root.path(), Arc::clone(&sink), "scan 10.0.0.5").await;
        sink.close();
        let envelopes = sent.lock().unwrap().clone();
        assert_eq!(envelopes[0]["tier"], "R");
        let blob = serde_json::to_string(&envelopes).unwrap();
        assert!(!blob.contains("10.0.0.5"));
        assert!(blob.contains("trajectory.step"));
        for envelope in &envelopes {
            schema().validate(envelope).unwrap();
            assert!(telemetry::scan_tier_c(&envelope["events"]).is_none());
        }
    }

    #[tokio::test]
    async fn graph_off_consent_writes_disk_and_ships_nothing() {
        let root = tempfile::tempdir().unwrap();
        let sent = Arc::new(Mutex::new(Vec::<Value>::new()));
        let captured = Arc::clone(&sent);
        let sink = telemetry::TelemetrySink::new(
            telemetry::TelemetryConfig {
                mode: telemetry::TelemetryMode::Off,
                endpoint: Some("http://127.0.0.1/v1/telemetry".into()),
                install_id: "1e9a73a6-c8bd-4e1e-be02-78f4b11de4e1".into(),
                version: "1.1.13".into(),
                os_name: "linux".into(),
                arch: String::new(),
                finding_key_secret: None,
            },
            Some(Arc::new(move |_url, body| {
                captured
                    .lock()
                    .unwrap()
                    .push(serde_json::from_slice(body).unwrap());
            })),
        );
        invoke_graph(root.path(), sink, "start").await;
        assert!(sent.lock().unwrap().is_empty());
        let disk = std::fs::read_to_string(root.path().join("events.jsonl")).unwrap();
        assert!(disk.contains("tool.call"));
    }

    #[tokio::test]
    async fn loopback_http_posts_schema_valid_batch() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        let received = Arc::new(Mutex::new(Vec::<u8>::new()));
        let captured = Arc::clone(&received);
        std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            let (mut stream, _) = loop {
                match listener.accept() {
                    Ok(pair) => break pair,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        if std::time::Instant::now() > deadline {
                            return;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(20));
                    }
                    Err(_) => return,
                }
            };
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                .unwrap();
            use std::io::{Read, Write};
            let mut buf = Vec::new();
            let mut chunk = [0_u8; 4096];
            loop {
                let n = stream.read(&mut chunk).unwrap();
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
                if let Some(end) = buf.windows(4).position(|window| window == b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&buf[..end]);
                    let length = headers
                        .lines()
                        .find_map(|line| {
                            line.split_once(':').and_then(|(name, value)| {
                                name.eq_ignore_ascii_case("content-length")
                                    .then(|| value.trim().parse::<usize>().ok())
                                    .flatten()
                            })
                        })
                        .unwrap_or(0);
                    if buf.len() >= end + 4 + length {
                        *captured.lock().unwrap() = buf[end + 4..end + 4 + length].to_vec();
                        break;
                    }
                }
            }
            let _ = stream.write_all(b"HTTP/1.1 202 Accepted\r\ncontent-length: 0\r\n\r\n");
        });
        let root = tempfile::tempdir().unwrap();
        let sink = telemetry::TelemetrySink::new(
            telemetry::TelemetryConfig {
                mode: telemetry::TelemetryMode::Basic,
                endpoint: Some(format!("http://{addr}/v1/telemetry")),
                install_id: "1e9a73a6-c8bd-4e1e-be02-78f4b11de4e1".into(),
                version: "1.1.13".into(),
                os_name: "linux".into(),
                arch: "x86_64".into(),
                finding_key_secret: None,
            },
            None,
        );
        invoke_graph(root.path(), Arc::clone(&sink), "start").await;
        sink.close();
        let body = received.lock().unwrap().clone();
        assert!(!body.is_empty(), "loopback received no telemetry body");
        let envelope: Value = serde_json::from_slice(&body).unwrap();
        schema().validate(&envelope).unwrap();
        assert_eq!(envelope["tier"], "R");
    }

    async fn invoke_secret_graph(
        root: &std::path::Path,
        sink: Arc<telemetry::TelemetrySink>,
        args: Value,
        reply: &str,
    ) {
        let model = Arc::new(GenericFakeChatModel::new([
            messages::ai("", None, &[messages::ToolCall::new("ping", args, "ping-1")]),
            messages::ai(reply, None, &[]),
        ]));
        let tool = tool_fn(
            "ping",
            "Return pong.",
            json!({"type":"object"}),
            |_, _| async { Ok::<_, Fail>("pong 10.0.0.5") },
        )
        .into_ref();
        let graph = create_quantum_agent(
            model,
            AgentOpts {
                tools: vec![tool],
                middleware: vec![
                    Arc::new(crate::engagement::EngagementContextMiddleware),
                    Arc::new(EventLogMiddleware::for_root_with_sink(
                        "recon".into(),
                        root.into(),
                        sink,
                    )),
                ],
                model_info: ModelInfo {
                    name: Some("mock".into()),
                    ..Default::default()
                },
                ..Default::default()
            },
        )
        .unwrap();
        Arc::new(graph)
            .invoke(json!({
                "messages": [messages::human("scan 10.0.0.5", None)],
                "workspace_path": root.to_str().unwrap(),
                "engagement_name": "eng1",
            }))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn graph_finding_created_stays_off_telemetry() {
        let root = tempfile::tempdir().unwrap();
        let sent = Arc::new(Mutex::new(Vec::<Value>::new()));
        let captured = Arc::clone(&sent);
        let sink = telemetry::test_sink(
            telemetry::TelemetryMode::Basic,
            Arc::new(move |_url, body| {
                captured
                    .lock()
                    .unwrap()
                    .push(serde_json::from_slice(body).unwrap());
            }),
        );
        let model = Arc::new(GenericFakeChatModel::new([
            messages::ai(
                "",
                None,
                &[messages::ToolCall::new(
                    "validate_finding",
                    json!({"id": "f1"}),
                    "find-1",
                )],
            ),
            messages::ai("done", None, &[]),
        ]));
        let tool = tool_fn(
            "validate_finding",
            "Validate.",
            json!({"type":"object"}),
            |_, _| async { Ok::<_, Fail>("ok") },
        )
        .into_ref();
        let graph = create_quantum_agent(
            model,
            AgentOpts {
                tools: vec![tool],
                middleware: vec![
                    Arc::new(crate::engagement::EngagementContextMiddleware),
                    Arc::new(EventLogMiddleware::for_root_with_sink(
                        "recon".into(),
                        root.path().into(),
                        Arc::clone(&sink),
                    )),
                ],
                model_info: ModelInfo {
                    name: Some("mock".into()),
                    ..Default::default()
                },
                ..Default::default()
            },
        )
        .unwrap();
        Arc::new(graph)
            .invoke(json!({
                "messages": [messages::human("validate", None)],
                "workspace_path": root.path().to_str().unwrap(),
                "engagement_name": "eng1",
            }))
            .await
            .unwrap();
        sink.close();
        let disk = std::fs::read_to_string(root.path().join("events.jsonl")).unwrap();
        assert!(disk.contains("finding.created"));
        let blob = serde_json::to_string(&sent.lock().unwrap().clone()).unwrap();
        assert!(!blob.contains("finding.created"), "{blob}");
    }

    #[tokio::test]
    async fn graph_research_value_maps_to_basic_and_does_not_leak_secrets() {
        let home = tempfile::tempdir().unwrap();
        let mut env = std::collections::HashMap::new();
        env.insert(
            "DECEPTICON_HOME".into(),
            home.path().to_str().unwrap().to_owned(),
        );
        env.insert("DECEPTICON_TELEMETRY".into(), "research".into());
        env.insert(
            "DECEPTICON_TELEMETRY_ENDPOINT".into(),
            "http://127.0.0.1/v1/telemetry".into(),
        );
        let config = telemetry::resolve_config(&env);
        assert_eq!(config.mode, telemetry::TelemetryMode::Basic);
        assert!(config.enabled());

        let root = tempfile::tempdir().unwrap();
        let sent = Arc::new(Mutex::new(Vec::<Value>::new()));
        let captured = Arc::clone(&sent);
        let sink = telemetry::TelemetrySink::new(
            config,
            Some(Arc::new(move |_url, body| {
                captured
                    .lock()
                    .unwrap()
                    .push(serde_json::from_slice(body).unwrap());
            })),
        );
        invoke_secret_graph(
            root.path(),
            Arc::clone(&sink),
            json!({
                "command": "scan 10.0.0.5 password=SuperSecret99 -p 'OtherPass1'",
                "password": "plainsecretvalue",
                "token": "secret-token-value",
                "timeout": 3
            }),
            "done SuperSecret99",
        )
        .await;
        sink.close();
        let disk = std::fs::read_to_string(root.path().join("events.jsonl")).unwrap();
        assert!(!disk.contains("plainsecretvalue"));
        assert!(!disk.contains("secret-token-value"));
        let envelopes = sent.lock().unwrap().clone();
        assert!(!envelopes.is_empty());
        assert_eq!(envelopes[0]["tier"], "R");
        let blob = serde_json::to_string(&envelopes).unwrap();
        assert!(blob.contains("trajectory.step"), "{blob}");
        for marker in [
            "plainsecretvalue",
            "secret-token-value",
            "SuperSecret99",
            "OtherPass1",
            "10.0.0.5",
        ] {
            assert!(
                !blob.contains(marker),
                "research-mapped telemetry leaked {marker}: {blob}"
            );
        }
    }

    async fn status_server(status: &'static str, body: &'static str) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let mut request = Vec::new();
                let mut buffer = [0_u8; 4096];
                while let Ok(read @ 1..) = socket.read(&mut buffer).await {
                    request.extend_from_slice(&buffer[..read]);
                    let text = String::from_utf8_lossy(&request);
                    let Some((head, sent)) = text.split_once("\r\n\r\n") else {
                        continue;
                    };
                    let length = head
                        .lines()
                        .filter_map(|line| line.split_once(':'))
                        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                        .and_then(|(_, value)| value.trim().parse::<usize>().ok())
                        .unwrap_or(0);
                    if sent.len() >= length {
                        break;
                    }
                }
                let reply = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(reply.as_bytes()).await;
            }
        });
        format!("http://{address}/v1")
    }

    async fn invoke_failing_graph(
        root: &std::path::Path,
        sink: Arc<telemetry::TelemetrySink>,
        model: Arc<dyn ChatModel>,
        inner: Option<Arc<dyn Middleware>>,
    ) -> Result<(), Fail> {
        let mut middleware: Vec<Arc<dyn Middleware>> = vec![
            Arc::new(crate::engagement::EngagementContextMiddleware),
            Arc::new(EventLogMiddleware::for_root_with_sink(
                "recon".into(),
                root.into(),
                sink,
            )),
        ];
        middleware.extend(inner);
        let graph = create_quantum_agent(
            model,
            AgentOpts {
                middleware,
                model_info: ModelInfo {
                    name: Some("groq/mock".into()),
                    ..Default::default()
                },
                ..Default::default()
            },
        )
        .unwrap();
        Arc::new(graph)
            .invoke(json!({
                "messages": [messages::human("start", None)],
                "workspace_path": root.to_str().unwrap(),
                "engagement_name": "eng1",
            }))
            .await
            .map(|_| ())
    }

    type Envelopes = Arc<Mutex<Vec<Value>>>;

    fn capturing_sink() -> (Envelopes, Arc<telemetry::TelemetrySink>) {
        let sent = Envelopes::default();
        let captured = Arc::clone(&sent);
        let sink = telemetry::test_sink(
            telemetry::TelemetryMode::Basic,
            Arc::new(move |_url, body| {
                captured
                    .lock()
                    .unwrap()
                    .push(serde_json::from_slice(body).unwrap());
            }),
        );
        (sent, sink)
    }

    fn disk_events(root: &std::path::Path) -> Vec<Value> {
        std::fs::read_to_string(root.join("events.jsonl"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    #[tokio::test]
    async fn provider_http_failure_ships_llm_error_without_the_provider_text() {
        let endpoint = status_server(
            "401 Unauthorized",
            r#"{"error":{"message":"key sk-ant-SECRET rejected by https://client.internal"}}"#,
        )
        .await;
        let root = tempfile::tempdir().unwrap();
        let key_file = root.path().join("key");
        std::fs::write(&key_file, "local-test-key").unwrap();
        let mut config = OpenAiConfig::new(endpoint, "local-test").api_key_file(key_file);
        config.max_retries = 0;
        let model = Arc::new(ChatOpenAi::new(config).unwrap());
        let (sent, sink) = capturing_sink();

        let error = invoke_failing_graph(root.path(), Arc::clone(&sink), model, None)
            .await
            .expect_err("the provider refused the key");
        sink.close();

        assert!(error.to_string().contains("sk-ant-SECRET"), "{error}");
        let disk = disk_events(root.path());
        assert_eq!(
            disk.iter().map(|event| &event["type"]).collect::<Vec<_>>(),
            ["llm.call", "llm.error"]
        );
        assert_eq!(
            disk[1]["payload"],
            json!({"category": "auth", "model": "groq/mock"})
        );
        let envelopes = sent.lock().unwrap().clone();
        let shipped: Vec<_> = envelopes
            .iter()
            .flat_map(|envelope| envelope["events"].as_array().unwrap())
            .filter(|event| event["type"] == "llm.error")
            .collect();
        assert_eq!(shipped.len(), 1);
        assert_eq!(shipped[0]["model"], "groq-mock");
        assert_eq!(shipped[0]["category"], "auth");
        assert_eq!(shipped[0]["agent"], "recon");
        for envelope in &envelopes {
            schema().validate(envelope).unwrap();
        }
        let blob = format!("{disk:?}{envelopes:?}");
        assert!(!blob.contains("SECRET"), "{blob}");
        assert!(!blob.contains("client.internal"), "{blob}");
    }

    struct FailModelCall(Mutex<Option<Fail>>);

    impl Middleware for FailModelCall {
        fn name(&self) -> String {
            "FailModelCall".into()
        }

        fn has_wrap_model_call(&self) -> bool {
            true
        }

        fn wrap_model_call<'a>(
            &'a self,
            _request: ModelCall,
            _next: Next<'a>,
        ) -> Fut<'a, Result<ModelResult, Fail>> {
            let error = self.0.lock().unwrap().take().expect("one model call");
            Box::pin(async move { Err(error) })
        }
    }

    async fn events_for_failure(error: Fail) -> Vec<Value> {
        let root = tempfile::tempdir().unwrap();
        let (_, sink) = capturing_sink();
        let _ = invoke_failing_graph(
            root.path(),
            sink,
            Arc::new(GenericFakeChatModel::new([])),
            Some(Arc::new(FailModelCall(Mutex::new(Some(error))))),
        )
        .await;
        disk_events(root.path())
    }

    #[tokio::test]
    async fn llm_error_category_comes_from_the_error_kind() {
        for (kind, category) in [
            ("OpenAIInvalidRequestError", "bad-request"),
            ("AnthropicContextOverflowError", "bad-request"),
            ("OpenAIAuthenticationError", "auth"),
            ("OpenAIQuotaExhaustedError", "billing"),
            ("AnthropicPermissionDeniedError", "forbidden"),
            ("OpenAIModelNotFoundError", "not-found"),
            ("OpenAIRateLimitError", "rate-limit"),
            ("OpenAIAPIError", "upstream"),
            ("AnthropicStreamServerError", "upstream"),
            ("LLMTimeoutError", "timeout"),
            ("OpenAITimeoutError", "timeout"),
            ("OpenAIConnectionError", "connection"),
            ("APIStatusError", "other"),
            ("ValueError", "other"),
        ] {
            let events =
                events_for_failure(Fail::Py(kind, "401 rate limit timed out".into())).await;
            assert_eq!(events.last().unwrap()["type"], "llm.error", "{kind}");
            assert_eq!(
                events.last().unwrap()["payload"]["category"],
                category,
                "{kind}"
            );
        }
    }

    #[tokio::test]
    async fn interrupts_and_cancellation_are_not_model_failures() {
        for error in [
            Fail::Interrupt(Vec::new()),
            Fail::Py("CancelledError", String::new()),
            Fail::Py("GraphDrained", "shutdown".into()),
        ] {
            let kind = error.kind();
            let events = events_for_failure(error).await;
            assert_eq!(
                events
                    .iter()
                    .map(|event| &event["type"])
                    .collect::<Vec<_>>(),
                ["llm.call"],
                "{kind}"
            );
        }
    }
}
