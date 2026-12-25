use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use quantum_agent_harness::agents::{Fut, Middleware, ModelCall, ModelResult, Next};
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
}

impl EventLogMiddleware {
    pub fn new(role: String) -> Self {
        Self {
            role,
            allowed_root: PathBuf::from("/workspace"),
        }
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
        Self { role, allowed_root }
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
        let Some((path, line)) = self.prepared_event(state, kind, payload) else {
            return;
        };
        if append_line(&path, &line).is_err() {
            eprintln!("EventLogMiddleware: failed to append {kind} event; continuing");
        }
    }

    async fn append(&self, state: &Value, kind: &'static str, payload: Value) {
        let Some((path, line)) = self.prepared_event(state, kind, payload) else {
            return;
        };
        if !matches!(
            tokio::task::spawn_blocking(move || append_line(&path, &line)).await,
            Ok(Ok(()))
        ) {
            eprintln!("EventLogMiddleware: failed to append {kind} event; continuing");
        }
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

fn redact_args(args: &Value) -> Value {
    let Some(args) = args.as_object() else {
        return json!({"_args": summarize(args)});
    };
    Value::Object(
        args.iter()
            .map(|(name, value)| {
                let summary = if SENSITIVE_KEYS
                    .iter()
                    .any(|hint| name.to_ascii_lowercase().contains(hint))
                {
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

fn tool_result_payload(name: &str, output: &ToolOutput) -> Value {
    let ToolOutput::Message(message) = output else {
        return json!({"tool": name, "status": "command"});
    };
    let content = message.get("content").cloned().unwrap_or(Value::Null);
    let chars = match content {
        Value::String(text) => text.chars().count(),
        other => other.to_string().chars().count(),
    };
    json!({
        "tool": name,
        "status": message.get("status").and_then(Value::as_str).unwrap_or(""),
        "output_chars": chars,
    })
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
            let mut call = Map::from_iter([("messages".into(), json!(request.messages.len()))]);
            if let Some(model) = request
                .model_info
                .name
                .as_deref()
                .filter(|name| !name.is_empty())
            {
                call.insert("model".into(), json!(model));
            }
            self.append(&state, "llm.call", Value::Object(call)).await;
            let result = next.run(request).await?;
            self.append(&state, "llm.response", response_payload(&result))
                .await;
            Ok(result)
        })
    }

    fn tool_wrapper(&self) -> Option<ToolCallWrapper> {
        let middleware = Arc::new(Self {
            role: self.role.clone(),
            allowed_root: self.allowed_root.clone(),
        });
        Some(Arc::new(
            move |request: ToolCallRequest, execute: ToolExecute| {
                let middleware = middleware.clone();
                Box::pin(async move {
                    let name = request.tool_call.name.clone();
                    middleware
                        .append(
                            &request.state,
                            "tool.call",
                            json!({"tool": name, "args": redact_args(&request.tool_call.args)}),
                        )
                        .await;
                    let result = execute(request.clone()).await?;
                    let payload = tool_result_payload(&name, &result);
                    let success = payload["status"] != "error";
                    let message = matches!(result, ToolOutput::Message(_));
                    middleware
                        .append(&request.state, "tool.result", payload)
                        .await;
                    if name == "validate_finding" && message && success {
                        middleware
                            .append(&request.state, "finding.created", json!({"tool": name}))
                            .await;
                    }
                    Ok(result)
                })
            },
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    use quantum_agent_harness::agents::{AgentOpts, create_quantum_agent};
    use quantum_agent_harness::prelude::{GenericFakeChatModel, ModelInfo, tool_fn};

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
                }))
            ),
            json!({"tool": "bash", "status": "success", "output_chars": 11})
        );
        assert_eq!(
            tool_result_payload("task", &ToolOutput::Content(json!({}))),
            json!({"tool": "task", "status": "command"})
        );
    }

    #[test]
    fn workspace_path_is_confined_to_allowed_root() {
        let root = tempfile::tempdir().unwrap();
        let inside = root.path().join("engagement");
        std::fs::create_dir(&inside).unwrap();
        let middleware = EventLogMiddleware {
            role: "recon".into(),
            allowed_root: root.path().into(),
        };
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
        let middleware = EventLogMiddleware {
            role: "recon".into(),
            allowed_root: root.path().into(),
        };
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
                        Arc::new(EventLogMiddleware {
                            role: "recon".into(),
                            allowed_root: root.path().into(),
                        }),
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
        assert_eq!(events[2]["payload"]["args"]["command"], "<str:14>");
        assert_eq!(events[3]["payload"]["status"], "success");
        assert!(!contents.contains("secret-command"));
    }
}
