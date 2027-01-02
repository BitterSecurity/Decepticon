//! Decepticon's four Bash tools on an admitted OpenShell sandbox session.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use quantum_agent_harness::backends::Fut;
use quantum_agent_harness::prelude::*;
use regex::Regex;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::sandbox::client::{SandboxDaemonClient, normalize_workspace};
use crate::sandbox::local::LocalBindingResolver;
use crate::sandbox::work_graph::WorkGraphScope;
use crate::sandbox_notification::format_output;

const INLINE_LIMIT: usize = 15_000;
/// Copies kept at each end of a collapsed run of identical lines.
const REPEAT_KEEP: usize = 5;
const STATUS_PREFIXES: &[&str] = &[
    "[BACKGROUND]",
    "[RUNNING",
    "[DONE",
    "[IDLE]",
    "[KILLED]",
    "[EMPTY]",
    "[STALE]",
    "[AUTO-BACKGROUND]",
    "[SIZE LIMIT]",
    "[TIMEOUT]",
    "[ERROR]",
    "[UNKNOWN]",
    "[session:",
    "[cwd:",
];

#[derive(Default)]
struct PassiveReads(Mutex<HashMap<(String, String), (String, usize)>>);

impl PassiveReads {
    fn reset(&self, workspace: &str, session: &str) {
        if let Ok(mut entries) = self.0.lock() {
            entries.remove(&(workspace.into(), session.into()));
        }
    }

    fn note(&self, workspace: &str, session: &str, output: &str) -> String {
        let Ok(mut entries) = self.0.lock() else {
            return String::new();
        };
        let entry = entries
            .entry((workspace.into(), session.into()))
            .or_insert_with(|| (String::new(), 0));
        entry.1 = if entry.0 == output { entry.1 + 1 } else { 1 };
        entry.0 = output.into();
        if entry.1 < 3 {
            return String::new();
        }
        format!(
            "\n\n[STALE] session='{session}' returned identical output across 3 consecutive passive reads. Either the shell is wedged or the background job is quiet — further polling cannot unwedge it. Pivot now:\n  (a) bash_kill('{session}') and try a different attack vector;\n  (b) read the underlying log file directly (e.g. cat .sessions/{session}.log) to confirm progress before resuming;\n  (c) only continue waiting if a SEPARATE operation is making concrete progress.\n"
        )
    }
}

fn workspace(state: &Value, exact_work_root: bool) -> Result<String, Fail> {
    let raw = state.get("workspace_path").and_then(Value::as_str);
    if exact_work_root {
        WorkGraphScope::require_workspace(raw).map_err(fail)?;
    }
    let normalized = normalize_workspace(raw);
    if raw.is_some_and(|path| {
        (normalized == "/workspace" && path.trim() != "/workspace")
            || path.split('/').any(|part| part == "." || part == "..")
    }) {
        return Err(fail("Invalid sandbox workspace path".into()));
    }
    Ok(normalized)
}

fn session(value: &str) -> Result<String, Fail> {
    if value.is_empty()
        || value.len() > 64
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte))
    {
        return Err(fail("Invalid sandbox session name".into()));
    }
    Ok(value.into())
}

fn argument<'a>(args: &'a serde_json::Map<String, Value>, key: &str, default: &'a str) -> &'a str {
    args.get(key).and_then(Value::as_str).unwrap_or(default)
}

fn fail(error: String) -> Fail {
    Fail::Py("RuntimeError", error)
}

fn exit_hint(code: i64) -> String {
    let message = match code {
        0 => return String::new(),
        1 => "general error",
        2 => "misuse of shell builtin",
        126 => "permission denied (not executable)",
        127 => "command not found — tool may not be installed (try: apt-get install -y <pkg>)",
        128 => "invalid exit argument",
        130 => "interrupted by Ctrl+C (SIGINT)",
        137 => "killed (SIGKILL) — likely OOM or size limit exceeded",
        139 => "segmentation fault (SIGSEGV)",
        143 => "terminated (SIGTERM)",
        other if other > 128 => return format!(" — killed by signal {}", other - 128),
        _ => return String::new(),
    };
    format!(" — {message}")
}

fn strip_ansi(output: &str) -> String {
    Regex::new(r"\x1b\[[0-9;]*[a-zA-Z]|\x1b\][^\x07]*\x07|\x1b[()][AB012]")
        .expect("static ANSI pattern")
        .replace_all(output, "")
        .into_owned()
}

/// Shortens runs of identical lines. Lines that differ anywhere are kept:
/// scanner results often share a long prefix and differ only at the end.
fn collapse_identical_lines(text: &str) -> String {
    let lines: Vec<&str> = text.split('\n').collect();
    let mut result: Vec<Cow<str>> = Vec::with_capacity(lines.len());
    for run in lines.chunk_by(|left, right| left == right) {
        if run.len() <= REPEAT_KEEP * 2 || run[0].trim().is_empty() {
            result.extend(run.iter().map(|line| Cow::Borrowed(*line)));
            continue;
        }
        let kept = || std::iter::repeat_n(Cow::Borrowed(run[0]), REPEAT_KEEP);
        result.extend(kept());
        result.push(Cow::Owned(format!(
            "  [... {} identical lines omitted ...]",
            run.len() - REPEAT_KEEP * 2
        )));
        result.extend(kept());
    }
    result.join("\n")
}

async fn save_to_scratch(
    client: &SandboxDaemonClient,
    output: String,
    filename: &str,
    workspace: &str,
) -> Result<(), String> {
    client
        .execute(&format!("mkdir -p {workspace}/.scratch"), None)
        .await?;
    let uploaded = client
        .upload_files(&[(filename.into(), output.into_bytes())])
        .await?;
    match uploaded.as_slice() {
        [file] => file.error.clone().map_or(Ok(()), Err),
        _ => Err("unexpected_response".into()),
    }
}

/// Returns the collapsed output, or a preview of it once the complete output
/// is saved to scratch. `/workspace` is a root shared between engagements
/// unless `exact_work_root` says it belongs to one Work sandbox.
async fn inline_or_scratch(
    client: &SandboxDaemonClient,
    output: String,
    session: &str,
    workspace: &str,
    exact_work_root: bool,
) -> Result<String, String> {
    let view = collapse_identical_lines(&output);
    if view.chars().count() <= INLINE_LIMIT
        || STATUS_PREFIXES
            .iter()
            .any(|prefix| view.starts_with(prefix))
    {
        return Ok(view);
    }
    if workspace == WorkGraphScope::WORKSPACE && !exact_work_root {
        let preview = log_preview(client, view, session, workspace).await;
        return Ok(format!(
            "[No engagement workspace was available, so output was not written to the root scratch directory.]\n{preview}"
        ));
    }
    let head = view.chars().take(2_000).collect::<String>();
    let tail = view
        .chars()
        .rev()
        .take(1_000)
        .collect::<String>()
        .chars()
        .rev()
        .collect::<String>();
    let lines = output.matches('\n').count() + 1;
    let chars = output.chars().count();
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| error.to_string())?
        .as_secs();
    let filename = format!(
        "{workspace}/.scratch/{session}_{stamp}_{}.txt",
        &Uuid::new_v4().simple().to_string()[..6]
    );
    // The command has already run, so a failed save must not fail the call.
    if let Err(error) = save_to_scratch(client, output, &filename, workspace).await {
        let preview = log_preview(client, view, session, workspace).await;
        return Ok(format!("[Output offload failed: {error}]\n{preview}"));
    }
    Ok(format!(
        "{}\n\n[... {lines} lines / {chars} chars — full output saved to {filename} ...]\n\n...{}\n\n[Full output: {filename} — use read_file or grep to search specific content]",
        head.trim(),
        tail.trim()
    ))
}

/// Bounds text that is not saved to scratch. The session log already holds the
/// complete output, so long text points there; without a log path it is
/// returned whole.
async fn log_preview(
    client: &SandboxDaemonClient,
    view: String,
    session: &str,
    workspace: &str,
) -> String {
    if view.chars().count() <= INLINE_LIMIT {
        return view;
    }
    match client.session_log_path(session, Some(workspace)).await {
        Ok(path) => format_output(&view, Some(&path)),
        Err(_) => view,
    }
}

type ClientResolver =
    Arc<dyn Fn(String) -> Fut<'static, Result<Arc<SandboxDaemonClient>, String>> + Send + Sync>;

/// Use an already admitted client. Primarily useful for one-boundary callers
/// and tests; the multi-engagement host uses `admitted_bash_tools`.
pub fn bash_tools(client: Arc<SandboxDaemonClient>) -> Vec<ToolRef> {
    let resolve: ClientResolver = Arc::new(move |_| {
        let client = client.clone();
        Box::pin(async move { Ok(client) })
    });
    bash_tools_with_resolver(resolve, false)
}

/// Resolve the approved OpenShell binding for every tool call. All four tools
/// share the same resolver and the same passive-read tracker.
pub fn admitted_bash_tools(resolver: Arc<LocalBindingResolver>) -> Vec<ToolRef> {
    let resolve: ClientResolver = Arc::new(move |workspace| {
        let resolver = resolver.clone();
        Box::pin(async move { Ok(resolver.resolve(&workspace).await?.daemon.clone()) })
    });
    bash_tools_with_resolver(resolve, false)
}

pub(crate) fn work_bash_tools(scope: WorkGraphScope) -> Vec<ToolRef> {
    let resolve: ClientResolver = Arc::new(move |workspace| {
        let scope = scope.clone();
        Box::pin(async move { scope.daemon_for_workspace(&workspace) })
    });
    bash_tools_with_resolver(resolve, true)
}

fn bash_tools_with_resolver(client: ClientResolver, exact_work_root: bool) -> Vec<ToolRef> {
    let reads = Arc::new(PassiveReads::default());
    let bash_client = client.clone();
    let bash_reads = reads.clone();
    let bash = tool_fn(
        "bash",
        "Execute a command in a persistent sandbox tmux session. A one-line description is required.",
        json!({"type":"object","properties":{
            "command":{"type":"string","default":""},
            "is_input":{"type":"boolean","default":false},
            "session":{"type":"string","default":"main"},
            "timeout":{"type":"integer","default":120},
            "background":{"type":"boolean","default":false},
            "description":{"type":"string"}
        },"required":["description"]}),
        move |args, runtime| {
            let client = bash_client.clone();
            let reads = bash_reads.clone();
            async move {
                let workspace = workspace(&runtime.state, exact_work_root)?;
                let session = session(argument(&args, "session", "main"))?;
                let raw = argument(&args, "command", "");
                let is_input = args.get("is_input").and_then(Value::as_bool).unwrap_or(false);
                let command = if is_input { raw } else { raw.trim_matches('\n') }.to_string();
                let timeout = args.get("timeout").and_then(Value::as_i64).unwrap_or(120);
                if !(1..=3600).contains(&timeout) {
                    return Err(fail("bash timeout must be between 1 and 3600 seconds".into()));
                }
                let client = client(workspace.clone()).await.map_err(fail)?;
                let background = args.get("background").and_then(Value::as_bool).unwrap_or(false);
                if background && !command.is_empty() {
                    reads.reset(&workspace, &session);
                    client.start_background(&command, &session, Some(&workspace)).await.map_err(fail)?;
                    return Ok::<_, Fail>(format!(
                        "[BACKGROUND] Command started in session '{session}'.\nDo NOT poll — you will be notified when it completes.\nDo productive work NOW (curl/dig/whois on 'main', enumerate other targets, etc).\nInspect early progress with bash_output(session=\"{session}\")."
                    ));
                }
                let passive = command.is_empty() && !is_input;
                if !passive {
                    reads.reset(&workspace, &session);
                }
                let output = client.execute_tmux_async(&command, &session, Some(timeout), is_input, Some(&workspace)).await.map_err(fail)?;
                let mut output = strip_ansi(&output);
                if passive {
                    output.push_str(&reads.note(&workspace, &session, &output));
                }
                inline_or_scratch(&client, output, &session, &workspace, exact_work_root).await.map_err(fail)
            }
        },
    ).into_ref();
    let output_client = client.clone();
    let output_reads = reads.clone();
    let bash_output = tool_fn(
        "bash_output",
        "Retrieve new output and completion status from a sandbox session.",
        json!({"type":"object","properties":{"session":{"type":"string","default":"main"}}}),
        move |args, runtime| {
            let client = output_client.clone();
            let reads = output_reads.clone();
            async move {
                let workspace = workspace(&runtime.state, exact_work_root)?;
                let session = session(argument(&args, "session", "main"))?;
                let client = client(workspace.clone()).await.map_err(fail)?;
                let job = client.poll_completion(&session, Some(&workspace)).await.map_err(fail)?;
                let diff = client.read_session_log_diff(&session, Some(&workspace)).await.map_err(fail)?;
                let diff = collapse_identical_lines(&strip_ansi(&diff));
                let diff = log_preview(&client, diff, &session, &workspace).await;
                let Some(job) = job else {
                    reads.reset(&workspace, &session);
                    return Ok::<_, Fail>(format!("[IDLE] No background job in session '{session}'.{}", if diff.is_empty() { String::new() } else { format!("\n{diff}") }));
                };
                let duration = client.job_elapsed(&job).map_err(fail)?;
                if job.status == "done" {
                    client.mark_consumed(&session, Some(&workspace)).map_err(fail)?;
                    reads.reset(&workspace, &session);
                    let body = if diff.is_empty() { "(no new output)" } else { &diff };
                    let code = job.exit_code.map_or("None".into(), |code| code.to_string());
                    let hint = job.exit_code.map_or(String::new(), exit_hint);
                    return Ok(format!("[DONE exit={code}{hint} elapsed={duration:.1}s] session='{session}' command='{}'\n{body}", job.command));
                }
                let body = if diff.is_empty() { "(no new output yet)" } else { &diff };
                let mut response = format!("[RUNNING elapsed={duration:.1}s] session='{session}' command='{}'\n{body}", job.command);
                if diff.is_empty() {
                    response.push_str(&reads.note(&workspace, &session, "<<NO_NEW_BYTES>>"));
                } else {
                    reads.reset(&workspace, &session);
                }
                Ok(response)
            }
        },
    ).into_ref();
    let kill_client = client.clone();
    let kill_reads = reads;
    let bash_kill = tool_fn(
        "bash_kill",
        "Terminate a sandbox session and preserve its log.",
        json!({"type":"object","properties":{"session":{"type":"string"}},"required":["session"]}),
        move |args, runtime| {
            let client = kill_client.clone();
            let reads = kill_reads.clone();
            async move {
                let workspace = workspace(&runtime.state, exact_work_root)?;
                let session = session(argument(&args, "session", ""))?;
                let client = client(workspace.clone()).await.map_err(fail)?;
                client
                    .kill_session(&session, Some(&workspace))
                    .await
                    .map_err(fail)?;
                reads.reset(&workspace, &session);
                let log = client
                    .session_log_path(&session, Some(&workspace))
                    .await
                    .map_err(fail)?;
                Ok::<_, Fail>(format!(
                    "[KILLED] session '{session}' terminated. Log preserved at {log}."
                ))
            }
        },
    )
    .into_ref();
    let bash_status = tool_fn(
        "bash_status",
        "List tracked background jobs in the current sandbox workspace.",
        json!({"type":"object","properties":{}}),
        move |_, runtime| {
            let client = client.clone();
            async move {
                let workspace = workspace(&runtime.state, exact_work_root)?;
                let client = client(workspace.clone()).await.map_err(fail)?;
                let jobs = client.local_jobs(Some(&workspace)).map_err(fail)?;
                for job in jobs.iter().filter(|job| job.status == "running") {
                    client
                        .poll_completion(&job.session, Some(&workspace))
                        .await
                        .map_err(fail)?;
                }
                let jobs = client.local_jobs(Some(&workspace)).map_err(fail)?;
                if jobs.is_empty() {
                    return Ok::<_, Fail>("[EMPTY] No tracked background jobs.".to_string());
                }
                let mut rows = vec![
                    "session | status | elapsed | command".to_string(),
                    "--------+--------+---------+--------".to_string(),
                ];
                for job in jobs {
                    let status = if job.status == "running" {
                        "running".into()
                    } else {
                        format!(
                            "done(exit={}){}",
                            job.exit_code.map_or("None".into(), |code| code.to_string()),
                            if job.consumed { " consumed" } else { "" }
                        )
                    };
                    rows.push(format!(
                        "{} | {status} | {:.1}s | {}",
                        job.session,
                        client.job_elapsed(&job).map_err(fail)?,
                        job.command.chars().take(60).collect::<String>()
                    ));
                }
                Ok(rows.join("\n"))
            }
        },
    )
    .into_ref();
    vec![bash, bash_output, bash_kill, bash_status]
}

#[cfg(test)]
mod tests {
    use super::*;
    use quantum_agent_harness::agents::{AgentOpts, create_quantum_agent};
    use quantum_agent_harness::backends::Fut;
    use std::sync::Mutex;

    use crate::sandbox::client::SessionRequest;

    #[derive(Default)]
    struct FakeSession {
        seen: Mutex<Vec<(String, Value)>>,
        completion: Mutex<Option<Value>>,
        output: Mutex<Option<String>>,
        fail_log_path: bool,
        fail_upload: bool,
    }

    impl SessionRequest for FakeSession {
        fn request<'a>(
            &'a self,
            path: &'a str,
            body: Value,
            _timeout: f64,
        ) -> Fut<'a, Result<Value, String>> {
            self.seen
                .lock()
                .expect("routes")
                .push((path.into(), body.clone()));
            let completion = self.completion.lock().expect("completion").clone();
            let output = self.output.lock().expect("output").clone();
            let fail_log_path = self.fail_log_path;
            let upload_error = self.fail_upload.then_some("permission_denied");
            Box::pin(async move {
                Ok(match path {
                    "/execute_tmux" => json!({
                        "output": output.unwrap_or("\u{1b}[31mprobe result\u{1b}[0m".into())
                    }),
                    "/execute" => json!({"output":"","exit_code":0}),
                    "/upload_files" => json!({"files":[{
                        "path": body["files"][0]["path"], "error": upload_error
                    }]}),
                    "/start_background" => json!({"ok":true}),
                    "/poll_completion" => json!({"job":completion}),
                    "/read_session_log_diff" => json!({"diff":output.unwrap_or_default()}),
                    "/kill_session" => json!({"ok":true}),
                    "/session_log_path" if fail_log_path => Err("log path unavailable")?,
                    "/session_log_path" => json!({"path":"/workspace/eng/.sessions/probe.log"}),
                    _ => Err(format!("unexpected route {path}"))?,
                })
            })
        }
    }

    async fn invoke_with_tools(
        name: &str,
        args: Value,
        tools: Vec<ToolRef>,
        workspace: &str,
    ) -> Value {
        let model = Arc::new(GenericFakeChatModel::new([
            messages::ai("", None, &[messages::ToolCall::new(name, args, "tool-1")]),
            messages::ai("complete", None, &[]),
        ]));
        let graph = create_quantum_agent(
            model,
            AgentOpts {
                name: Some("recon".into()),
                tools,
                middleware: vec![Arc::new(crate::engagement::EngagementContextMiddleware)],
                model_info: ModelInfo::default(),
                ..Default::default()
            },
        )
        .expect("graph");
        Arc::new(graph)
            .invoke(
                json!({"messages":[{"role":"user","content":"probe"}],"workspace_path":workspace}),
            )
            .await
            .expect("invoke")
            .value
    }

    async fn invoke_tool(name: &str, args: Value, client: Arc<SandboxDaemonClient>) -> Value {
        invoke_with_tools(name, args, bash_tools(client), "/workspace/eng").await
    }

    #[tokio::test]
    async fn bash_resolves_each_runs_admitted_client() {
        let left = Arc::new(FakeSession::default());
        let right = Arc::new(FakeSession::default());
        let left_client = Arc::new(SandboxDaemonClient::with_request_transport(left.clone()));
        let right_client = Arc::new(SandboxDaemonClient::with_request_transport(right.clone()));
        let resolve: ClientResolver = Arc::new(move |workspace| {
            let selected = if workspace == "/workspace/left" {
                left_client.clone()
            } else {
                right_client.clone()
            };
            Box::pin(async move { Ok(selected) })
        });
        for workspace in ["/workspace/left", "/workspace/right"] {
            invoke_with_tools(
                "bash",
                json!({"command":"echo probe","description":"Probe the target"}),
                bash_tools_with_resolver(resolve.clone(), false),
                workspace,
            )
            .await;
        }
        assert_eq!(left.seen.lock().expect("left routes").len(), 1);
        assert_eq!(right.seen.lock().expect("right routes").len(), 1);
        assert_eq!(
            left.seen.lock().expect("left routes")[0].1["workspace_path"],
            "/workspace/left"
        );
        assert_eq!(
            right.seen.lock().expect("right routes")[0].1["workspace_path"],
            "/workspace/right"
        );
    }

    #[tokio::test]
    async fn graph_bash_call_uses_scoped_openshell_route() {
        let fake = Arc::new(FakeSession::default());
        let client = Arc::new(SandboxDaemonClient::with_request_transport(fake.clone()));
        let value = invoke_tool(
            "bash",
            json!({"command":"\necho probe\n","description":"Probe the target"}),
            client,
        )
        .await;
        let calls = fake.seen.lock().expect("routes");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "/execute_tmux");
        assert_eq!(calls[0].1["command"], "echo probe");
        assert_eq!(calls[0].1["workspace_path"], "/workspace/eng");
        let messages = value["messages"].as_array().expect("messages");
        assert!(
            messages
                .iter()
                .any(|message| messages::content_text(message) == "probe result")
        );
    }

    #[tokio::test]
    async fn graph_background_call_registers_workspace_scoped_job() {
        let fake = Arc::new(FakeSession::default());
        let client = Arc::new(SandboxDaemonClient::with_request_transport(fake.clone()));
        let value = invoke_tool(
            "bash",
            json!({"command":"sleep 1","description":"Wait for probe","session":"probe","background":true}),
            client.clone(),
        )
        .await;
        assert_eq!(fake.seen.lock().expect("routes")[0].0, "/start_background");
        assert!(client.local_job("probe", Some("/workspace/eng")).is_some());
        let messages = value["messages"].as_array().expect("messages");
        assert!(
            messages
                .iter()
                .any(|message| messages::content_text(message).contains("[BACKGROUND]"))
        );
    }

    #[tokio::test]
    async fn background_completion_stays_consumed_and_uses_monotonic_duration() {
        let fake = Arc::new(FakeSession::default());
        *fake.completion.lock().expect("completion") = Some(json!({
            "session":"probe","key":"eng:probe","command":"sleep 1",
            "initial_markers":0,"started_at":10.0,"workspace_path":"/workspace/eng",
            "status":"done","exit_code":0,"completed_at":12.5,"consumed":false
        }));
        let client = Arc::new(SandboxDaemonClient::with_request_transport(fake));
        let value = invoke_tool("bash_output", json!({"session":"probe"}), client.clone()).await;
        let messages = value["messages"].as_array().expect("messages");
        assert!(
            messages
                .iter()
                .any(|message| messages::content_text(message)
                    .contains("[DONE exit=0 elapsed=2.5s]"))
        );
        let value = invoke_tool("bash_status", json!({}), client.clone()).await;
        let messages = value["messages"].as_array().expect("messages");
        assert!(
            messages
                .iter()
                .any(|message| messages::content_text(message).contains("done(exit=0) consumed"))
        );
        assert!(
            client
                .local_job("probe", Some("/workspace/eng"))
                .expect("job")
                .consumed
        );
    }

    #[tokio::test]
    async fn kill_clears_only_the_selected_workspace_job() {
        let fake = Arc::new(FakeSession::default());
        let client = Arc::new(SandboxDaemonClient::with_request_transport(fake));
        invoke_tool("bash", json!({"command":"sleep 1","description":"Start probe","session":"probe","background":true}), client.clone()).await;
        let value = invoke_tool("bash_kill", json!({"session":"probe"}), client.clone()).await;
        let messages = value["messages"].as_array().expect("messages");
        assert!(
            messages
                .iter()
                .any(|message| messages::content_text(message).contains("[KILLED]"))
        );
        assert!(client.local_job("probe", Some("/workspace/eng")).is_none());
    }

    #[test]
    fn only_identical_lines_are_collapsed() {
        let original = format!(
            "\u{1b}[31m{}\u{1b}[0m",
            "repeated-line-1234567890\n".repeat(13)
        );
        let output = collapse_identical_lines(&strip_ansi(&original));
        assert!(!output.contains('\u{1b}'));
        assert!(output.contains("[... 3 identical lines omitted ...]"));

        let urls = url_list(200);
        assert_eq!(collapse_identical_lines(&urls), urls);
        let at_limit = ["same"; REPEAT_KEEP * 2].join("\n");
        assert_eq!(collapse_identical_lines(&at_limit), at_limit);
        let blank = "\n".repeat(40);
        assert_eq!(collapse_identical_lines(&blank), blank);
    }

    fn url_list(count: usize) -> String {
        (0..count)
            .map(|index| format!("https://app.example.com/page{index} [200]"))
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn tool_text(value: &Value) -> String {
        value["messages"]
            .as_array()
            .expect("messages")
            .iter()
            .find(|message| message["type"] == "tool")
            .map(messages::content_text)
            .expect("tool message")
    }

    fn uploaded_text(fake: &FakeSession) -> Option<String> {
        use base64::Engine;
        fake.seen
            .lock()
            .expect("routes")
            .iter()
            .find(|(path, _)| path == "/upload_files")
            .map(|(_, body)| {
                let data = body["files"][0]["data_b64"].as_str().expect("upload data");
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(data)
                    .expect("base64");
                String::from_utf8(bytes).expect("UTF-8")
            })
    }

    #[tokio::test]
    async fn scratch_file_holds_every_output_line() {
        let output = format!("{}\n{}", "same line\n".repeat(30), url_list(600));
        let fake = Arc::new(FakeSession::default());
        *fake.output.lock().expect("output") = Some(output.clone());
        let client = Arc::new(SandboxDaemonClient::with_request_transport(fake.clone()));
        let value = invoke_tool(
            "bash",
            json!({"command":"httpx -l urls","description":"Probe URLs"}),
            client,
        )
        .await;
        assert_eq!(uploaded_text(&fake).as_deref(), Some(output.as_str()));
        let text = tool_text(&value);
        assert!(text.contains("[... 20 identical lines omitted ...]"));
        assert!(text.contains("full output saved to /workspace/eng/.scratch/main_"));
    }

    /// Runs `bash` with long output; returns the saved file, if any, and the reply.
    async fn run_long_bash(
        fake: FakeSession,
        workspace: &str,
        exact_work_root: bool,
    ) -> (Option<String>, String) {
        *fake.output.lock().expect("output") = Some(url_list(600));
        let fake = Arc::new(fake);
        let client = Arc::new(SandboxDaemonClient::with_request_transport(fake.clone()));
        let resolve: ClientResolver = Arc::new(move |_| {
            let client = client.clone();
            Box::pin(async move { Ok(client) })
        });
        let value = invoke_with_tools(
            "bash",
            json!({"command":"httpx -l urls","description":"Probe URLs"}),
            bash_tools_with_resolver(resolve, exact_work_root),
            workspace,
        )
        .await;
        (uploaded_text(&fake), tool_text(&value))
    }

    #[tokio::test]
    async fn work_root_output_is_saved_but_a_shared_root_is_not() {
        let (saved, text) = run_long_bash(FakeSession::default(), "/workspace", true).await;
        assert_eq!(saved, Some(url_list(600)));
        assert!(text.contains("full output saved to /workspace/.scratch/main_"));

        let (saved, text) = run_long_bash(FakeSession::default(), "/workspace", false).await;
        assert_eq!(saved, None);
        assert!(text.contains("not written to the root scratch directory"));
        assert!(text.contains("full log at /workspace/eng/.sessions/probe.log"));
    }

    #[tokio::test]
    async fn failed_save_keeps_the_command_result() {
        for (workspace, exact_work_root) in [("/workspace", true), ("/workspace/eng", false)] {
            let fake = FakeSession {
                fail_upload: true,
                ..Default::default()
            };
            let (_, text) = run_long_bash(fake, workspace, exact_work_root).await;
            assert!(text.starts_with("[Output offload failed: permission_denied]"));
            assert!(text.contains("page0 [200]"));
            assert!(text.contains("full log at "));
            assert!(!text.contains("[Full output:"));
        }
    }

    #[tokio::test]
    async fn long_session_diff_points_to_the_log_or_stays_whole() {
        let output = url_list(600);
        for fail_log_path in [false, true] {
            let fake = Arc::new(FakeSession {
                fail_log_path,
                ..Default::default()
            });
            *fake.output.lock().expect("output") = Some(output.clone());
            let client = Arc::new(SandboxDaemonClient::with_request_transport(fake.clone()));
            let text =
                tool_text(&invoke_tool("bash_output", json!({"session":"probe"}), client).await);
            if fail_log_path {
                assert!(text.contains(&output));
            } else {
                assert!(text.contains("full log at /workspace/eng/.sessions/probe.log"));
                assert!(text.chars().count() < INLINE_LIMIT);
            }
        }
    }

    #[test]
    fn passive_reads_warn_on_third_identical_result() {
        let reads = PassiveReads::default();
        assert!(reads.note("/workspace/a", "main", "same").is_empty());
        assert!(reads.note("/workspace/a", "main", "same").is_empty());
        assert!(
            reads
                .note("/workspace/a", "main", "same")
                .contains("[STALE]")
        );
        reads.reset("/workspace/a", "main");
        assert!(reads.note("/workspace/a", "main", "same").is_empty());
    }

    #[test]
    fn invalid_session_and_workspace_cannot_address_scratch_or_root() {
        assert!(session("../other").is_err());
        assert!(session("probe;rm").is_err());
        assert!(workspace(&json!({"workspace_path":"/workspace/../other"}), false).is_err());
        assert_eq!(
            workspace(&json!({"workspace_path":"/workspace/eng"}), false).expect("workspace"),
            "/workspace/eng"
        );
    }

    #[test]
    fn work_bash_requires_the_exact_workspace_root() {
        assert_eq!(
            workspace(&json!({"workspace_path":"/workspace"}), true).expect("Work root"),
            "/workspace"
        );
        assert!(workspace(&json!({"workspace_path":"/workspace/eng"}), true).is_err());
    }

    #[test]
    fn exit_hints_match_python_known_codes() {
        assert_eq!(exit_hint(0), "");
        assert!(exit_hint(127).contains("command not found"));
        assert_eq!(exit_hint(145), " — killed by signal 17");
    }
}
