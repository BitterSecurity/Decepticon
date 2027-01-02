//! Deliver completed sandbox jobs before the next model turn.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, LazyLock, Mutex};

use quantum_agent_harness::agents::{Fut, HookOut, Middleware};
use quantum_agent_harness::prelude::{Fail, NodeCtx, messages};
use regex::Regex;
use serde_json::{Map, Value, json};

use crate::sandbox::client::{BackgroundJob, SandboxDaemonClient, normalize_workspace};
use crate::sandbox::local::LocalBindingResolver;

const NOTIFIED_KEYS_MAX: usize = 4096;
const BINDINGS_MAX: usize = 128;
const PULL_RETRY_MAX: u8 = 3;
const INLINE_LIMIT: usize = 15_000;
const HEAD_CHARS: usize = 2_000;
const TAIL_CHARS: usize = 1_000;

static ANSI_ESCAPE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"\x1b\[[?0-9;]*[a-zA-Z~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b[()][AB012]|\x1b[=>]",
    )
    .expect("static terminal escape pattern")
});

type ClientResolver = Arc<
    dyn Fn(String) -> Fut<'static, Result<(String, Arc<SandboxDaemonClient>), String>>
        + Send
        + Sync,
>;

#[derive(Default)]
struct DeliveryState {
    notified: HashSet<String>,
    order: VecDeque<String>,
    attempts: HashMap<String, u8>,
}

impl DeliveryState {
    fn record(&mut self, key: String) {
        self.attempts.remove(&key);
        if self.notified.insert(key.clone()) {
            self.order.push_back(key);
        }
        while self.order.len() > NOTIFIED_KEYS_MAX {
            if let Some(old) = self.order.pop_front() {
                self.notified.remove(&old);
            }
        }
    }
}

#[derive(Default)]
struct DeliveryRegistry {
    bindings: HashMap<String, Arc<tokio::sync::Mutex<DeliveryState>>>,
    order: VecDeque<String>,
}

impl DeliveryRegistry {
    fn state_for(&mut self, binding_id: &str) -> Arc<tokio::sync::Mutex<DeliveryState>> {
        let state = self
            .bindings
            .entry(binding_id.into())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(DeliveryState::default())))
            .clone();
        self.order.retain(|key| key != binding_id);
        self.order.push_back(binding_id.into());
        while self.order.len() > BINDINGS_MAX {
            if let Some(old) = self.order.pop_front() {
                self.bindings.remove(&old);
            }
        }
        state
    }
}

/// Decepticon's background completion hook. A single instance can serve
/// several engagements because each tick resolves the approved binding anew.
pub struct SandboxNotificationMiddleware {
    resolve: ClientResolver,
    registry: Mutex<DeliveryRegistry>,
}

impl SandboxNotificationMiddleware {
    pub fn admitted(resolver: Arc<LocalBindingResolver>) -> Self {
        let resolve: ClientResolver = Arc::new(move |workspace| {
            let resolver = resolver.clone();
            Box::pin(async move {
                let binding = resolver.resolve(&workspace).await?;
                Ok((binding.source.sandbox_name().into(), binding.daemon.clone()))
            })
        });
        Self::with_resolver(resolve)
    }

    fn with_resolver(resolve: ClientResolver) -> Self {
        Self {
            resolve,
            registry: Mutex::new(DeliveryRegistry::default()),
        }
    }

    async fn deliver(&self, workspace: &str, ctx: &NodeCtx) -> Result<HookOut, Fail> {
        let (binding_id, client) = (self.resolve)(workspace.into())
            .await
            .map_err(|error| Fail::Py("RuntimeError", error))?;
        // Serialize reads and deduplication per sandbox: reading a session
        // diff advances its cursor, while separate engagements can continue.
        let binding_state = self
            .registry
            .lock()
            .map_err(|_| sandbox_error("Sandbox notification registry lock failed".into()))?
            .state_for(&binding_id);
        let mut delivery = binding_state.lock().await;
        let jobs = client.local_jobs(Some(workspace)).map_err(sandbox_error)?;
        for job in jobs.iter().filter(|job| job.status == "running") {
            if let Err(error) = client.poll_completion(&job.session, Some(workspace)).await {
                eprintln!(
                    "sandbox completion poll failed for {}: {error}",
                    job.session
                );
            }
        }
        let jobs = client.local_jobs(Some(workspace)).map_err(sandbox_error)?;
        let mut blocks = Vec::new();
        for job in jobs
            .into_iter()
            .filter(|job| job.status == "done" && !job.consumed)
        {
            // The daemon's mirror key is reused when a tmux session starts a
            // later job. Include its start time so that job can notify too.
            let key = format!("{}:{:016x}", job.key, job.started_at.to_bits());
            if delivery.notified.contains(&key) {
                continue;
            }
            let diff = match client
                .read_session_log_diff(&job.session, Some(workspace))
                .await
            {
                Ok(diff) => diff,
                Err(error) => {
                    let attempts = delivery.attempts.entry(key.clone()).or_default();
                    *attempts = attempts.saturating_add(1);
                    eprintln!(
                        "sandbox completion diff failed for {} (attempt {}): {error}",
                        job.session, attempts
                    );
                    if *attempts < PULL_RETRY_MAX {
                        continue;
                    }
                    String::new()
                }
            };
            let log_path = client
                .session_log_path(&job.session, Some(workspace))
                .await
                .ok();
            let output = format_output(&ANSI_ESCAPE.replace_all(&diff, ""), log_path.as_deref());
            let elapsed = client.job_elapsed(&job).unwrap_or(0.0);
            ctx.write(json!({
                "type": "background_complete",
                "agent": "sandbox",
                "tool": "bash",
                "session": job.session,
                "command": job.command,
                "exit_code": job.exit_code,
                "elapsed": elapsed,
                "content": output,
            }));
            blocks.push(format_block(&job, &output, elapsed));
            if let Err(error) = client.mark_consumed(&job.session, Some(workspace)) {
                eprintln!(
                    "sandbox completion consume failed for {}: {error}",
                    job.session
                );
            }
            delivery.record(key);
        }
        if blocks.is_empty() {
            return Ok(None);
        }
        let reminder = format!(
            "<system-reminder>\nBackground sandbox sessions completed. Output captured below (no need to call bash_output unless you want to re-inspect a session):\n\n{}\n</system-reminder>",
            blocks.join("\n\n")
        );
        Ok(Some(vec![(
            "messages".into(),
            json!([messages::human(&reminder, None)]),
        )]))
    }
}

impl Middleware for SandboxNotificationMiddleware {
    fn name(&self) -> String {
        "SandboxNotificationMiddleware".into()
    }

    fn has_before_model(&self) -> bool {
        true
    }

    fn before_model<'a>(
        &'a self,
        state: &'a Map<String, Value>,
        ctx: &'a NodeCtx,
    ) -> Fut<'a, Result<HookOut, Fail>> {
        Box::pin(async move {
            let Some(raw) = state.get("workspace_path").and_then(Value::as_str) else {
                return Ok(None);
            };
            let workspace = normalize_workspace(Some(raw));
            if workspace == "/workspace" && raw.trim() == "/workspace" {
                return Ok(None);
            }
            if workspace == "/workspace" || raw.split('/').any(|part| part == "." || part == "..") {
                return Err(sandbox_error("Invalid sandbox workspace path".into()));
            }
            self.deliver(&workspace, ctx).await
        })
    }
}

fn sandbox_error(error: String) -> Fail {
    Fail::Py("RuntimeError", error)
}

pub(crate) fn format_output(diff: &str, log_path: Option<&str>) -> String {
    let chars = diff.chars().count();
    if chars == 0 {
        return "(no output captured)".into();
    }
    if chars <= INLINE_LIMIT {
        return diff.into();
    }
    let head: String = diff.chars().take(HEAD_CHARS).collect();
    let tail: String = diff
        .chars()
        .rev()
        .take(TAIL_CHARS)
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    let location = log_path.map_or(String::new(), |path| format!(" — full log at {path}"));
    format!(
        "{}\n\n[... {chars} chars truncated{location} ...]\n\n{}",
        head.trim_end(),
        tail.trim_start()
    )
}

fn format_block(job: &BackgroundJob, output: &str, elapsed: f64) -> String {
    format!(
        "● Background command \"{}\" completed (exit code {}) — session={} elapsed={elapsed:.1}s\n```\n{output}\n```",
        job.command,
        job.exit_code.map_or("None".into(), |code| code.to_string()),
        job.session
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use quantum_agent_harness::backends::Fut as BackendFut;
    use quantum_agent_harness::prelude::*;
    use quantum_agent_harness::quantum_agent::checkpoint::value::BoxFut;
    use quantum_agent_harness::quantum_agent_llm::chat_model::ModelRequest;

    use crate::agent::{AgentBuild, build_agent};
    use crate::sandbox::client::SessionRequest;

    struct FakeSession {
        diff_reads: AtomicUsize,
        generation: AtomicUsize,
    }

    impl SessionRequest for FakeSession {
        fn request<'a>(
            &'a self,
            path: &'a str,
            _body: Value,
            _timeout: f64,
        ) -> BackendFut<'a, Result<Value, String>> {
            let generation = self.generation.load(Ordering::SeqCst);
            let response = match path {
                "/start_background" => Ok(json!({"ok": true})),
                "/poll_completion" => Ok(json!({"job": {
                    "session": "scan", "key": "scan-key",
                    "command": if generation == 0 { "nmap example.test" } else { "second scan" },
                    "initial_markers": 0,
                    "started_at": if generation == 0 { 1.0 } else { 4.0 },
                    "completed_at": if generation == 0 { 3.5 } else { 5.0 },
                    "workspace_path": "/workspace/eng", "status": "done",
                    "exit_code": 0, "consumed": false
                }})),
                "/read_session_log_diff" => {
                    let reads = self.diff_reads.fetch_add(1, Ordering::SeqCst);
                    if generation == 0 && reads < 2 {
                        Err("temporary read failure".into())
                    } else {
                        Ok(json!({"diff": if generation == 0 {
                            "\u{1b}[?2004lprobe result"
                        } else {
                            "second result"
                        }}))
                    }
                }
                "/session_log_path" => Ok(json!({"path": "/workspace/eng/.sessions/scan.log"})),
                _ => Err(format!("unexpected route: {path}")),
            };
            Box::pin(async move { response })
        }
    }

    struct CaptureModel(Arc<Mutex<Vec<Vec<Value>>>>);

    impl ChatModel for CaptureModel {
        fn invoke(&self, request: ModelRequest) -> BoxFut<Result<Value, Fail>> {
            let seen = self.0.clone();
            Box::pin(async move {
                seen.lock().expect("capture lock").push(request.messages);
                Ok(messages::ai("done", None, &[]))
            })
        }
    }

    #[tokio::test]
    async fn completion_waits_for_diff_then_delivers_once() {
        let fake = Arc::new(FakeSession {
            diff_reads: AtomicUsize::new(0),
            generation: AtomicUsize::new(0),
        });
        let client = Arc::new(SandboxDaemonClient::with_request_transport(fake.clone()));
        client
            .start_background("nmap example.test", "scan", Some("/workspace/eng"))
            .await
            .expect("background job registered");
        let controller = client.clone();
        let resolve: ClientResolver = Arc::new(move |_| {
            let client = client.clone();
            Box::pin(async move { Ok(("sandbox-1".into(), client)) })
        });
        let seen = Arc::new(Mutex::new(Vec::new()));
        let graph = Arc::new(
            build_agent(AgentBuild {
                model: Arc::new(CaptureModel(seen.clone())),
                role: "recon".into(),
                system_prompt: "Test specialist".into(),
                backend: Arc::new(StateBackend),
                subagents: vec![],
                tools: vec![],
                model_info: ModelInfo::default(),
                step_budget: None,
                budget: None,
                sandbox_notification: Some(Arc::new(SandboxNotificationMiddleware::with_resolver(
                    resolve,
                ))),
                model_override: None,
                run_controls: None,
            })
            .expect("graph"),
        );
        let input = || {
            json!({"messages": [{"role": "user", "content": "continue"}],
                "workspace_path": "/workspace/eng"})
        };
        for _ in 0..2 {
            graph.invoke(input()).await.expect("deferred invoke");
        }
        let mut events = Vec::new();
        invoke(
            &graph,
            &Saver::memory(),
            "notification-thread",
            Input::Value(input()),
            &RunOpts {
                stream: StreamCfg::new(&[StreamMode::Custom]),
                ..Default::default()
            },
            &mut |event| events.push(event),
        )
        .await
        .expect("completion invoke");
        graph.invoke(input()).await.expect("deduplicated invoke");
        fake.generation.store(1, Ordering::SeqCst);
        controller
            .start_background("second scan", "scan", Some("/workspace/eng"))
            .await
            .expect("reused session registered");
        graph.invoke(input()).await.expect("reused session invoke");
        assert_eq!(fake.diff_reads.load(Ordering::SeqCst), 4);
        assert!(events.iter().any(|event| matches!(
            event,
            Event::Custom(value)
                if value["type"] == "background_complete"
                    && value["session"] == "scan"
                    && value["content"] == "probe result"
        )));
        let calls = seen.lock().expect("capture lock");
        let reminders: Vec<Vec<String>> = calls
            .iter()
            .map(|messages| {
                messages
                    .iter()
                    .map(messages::content_text)
                    .filter(|text| text.contains("Background sandbox sessions completed"))
                    .collect()
            })
            .collect();
        assert_eq!(reminders.len(), 5);
        assert!(reminders[0].is_empty());
        assert!(reminders[1].is_empty());
        assert_eq!(reminders[2].len(), 1);
        assert!(reminders[2][0].contains("probe result"));
        assert!(!reminders[2][0].contains('\u{1b}'));
        assert!(reminders[3].is_empty());
        assert_eq!(reminders[4].len(), 1);
        assert!(reminders[4][0].contains("second result"));
    }

    #[test]
    fn long_output_preserves_head_tail_and_log_hint() {
        let output = format!("head{}tail", "x".repeat(15_000));
        let body = format_output(&output, Some("/workspace/eng/.sessions/scan.log"));
        assert!(body.starts_with("head"));
        assert!(body.ends_with("tail"));
        assert!(body.contains("15008 chars truncated"));
        assert!(body.contains("full log at /workspace/eng/.sessions/scan.log"));
    }
}
