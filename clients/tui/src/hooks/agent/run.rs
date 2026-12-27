//! Submitting messages, answering questions and resuming a paused run.

use std::rc::Rc;
use std::time::Duration;

use serde_json::{Map, Value, json};

use super::config::build_configurable;
use super::{Agent, RunState, StreamStats};
use crate::api::RunPayload;
use crate::commands::role_purpose::RolePurpose;
use crate::error::Result;
use crate::js;
use crate::signal::{AbortController, AbortSignal};
use crate::types::{ActiveQuestion, AgentEvent, EventKind};
use crate::utils::run_controls::read_run_controls;
use crate::utils::thread_store::thread_metadata;

/// Attempts at creating a thread while the server is still starting.
const CREATE_ATTEMPTS: u32 = 5;
const CREATE_RETRY: Duration = Duration::from_secs(2);

/// A checked run about to be sent.
struct Prepared {
    purpose: RolePurpose,
    configurable: Option<Value>,
}

impl Agent {
    /// Model and runtime controls, which travel as graph input.
    fn model_fields(&self) -> Result<Map<String, Value>> {
        let mut fields = Map::new();
        fields.insert("model_override".into(), self.host.model_override().into());
        if let Some(controls) = read_run_controls(&self.host.env)? {
            fields.insert("run_controls".into(), controls.to_value());
        }
        Ok(fields)
    }

    async fn check_run(&self, assistant: &str) -> Result<Prepared> {
        let purpose = self.assert_ready(assistant).await?;
        let workspace = self.view().workspace.clone();
        let configurable = build_configurable(&self.host.env, purpose, &workspace)?;
        Ok(Prepared {
            purpose,
            configurable,
        })
    }

    fn begin_streaming(&self) {
        self.update(|state| {
            state.run_state = RunState::Streaming;
            state.pending_tool = None;
            state.stream_stats = Some(StreamStats {
                start_time: js::now_ms(),
                ..StreamStats::default()
            });
        });
    }

    /// Start a run and follow it to its end.
    async fn stream(self: &Rc<Self>, run: &AbortController, assistant: &str, payload: RunPayload) {
        let thread = self.view().thread_id.clone().unwrap_or_default();
        let stream = self.client.stream_run(&thread, assistant, payload);
        let completed = match self.process_stream(stream, run).await {
            Ok(completed) => completed,
            Err(_) if run.is_aborted() => return,
            Err(error) => {
                self.update(|state| {
                    if !state.is_cancelling(run) {
                        state.error = Some(error.message);
                    }
                });
                false
            }
        };
        self.handle_stream_complete(run, completed);
    }

    /// Report a failure outside the stream itself, unless the run was aborted.
    fn finish_task(&self, run: &AbortController, result: Result<()>) {
        let Err(error) = result else { return };
        if run.is_aborted() {
            return;
        }
        self.update(|state| {
            state.error = Some(error.message);
            state.abort = None;
            state.run_id = None;
            state.reset_stream();
        });
    }

    /// Send a message. While a run is active, callers use `enqueue` instead.
    pub fn submit(self: &Rc<Self>, message: &str) {
        if let Some(refusal) = self.submit_refusal() {
            self.add_system_event(refusal);
            return;
        }
        if self.view().abort.is_some() {
            return;
        }
        let assistant = Some(self.host.assistant_override())
            .filter(|id| !id.is_empty())
            .unwrap_or_else(|| self.view().selected_assistant.clone());
        self.update(|state| {
            if state.thread_id.is_some() && assistant != state.thread_assistant {
                state.thread_id = None;
                state.last_count = 0;
                state.asked.clear();
            }
            state.thread_assistant.clone_from(&assistant);
            state.assistant_id.clone_from(&assistant);
        });
        if self.view().run_state == RunState::Paused {
            self.leave_paused_run();
        }
        self.update(|state| state.run_state = RunState::Connecting);
        self.add_event(AgentEvent::new(EventKind::User, message));
        let run = AbortController::default();
        self.update(|state| {
            state.abort = Some(run.clone());
            state.ready = None;
            state.error = None;
        });
        let (agent, message) = (self.clone(), message.to_owned());
        tokio::task::spawn_local(async move {
            let result = agent.run_message(&run, &assistant, &message).await;
            agent.finish_task(&run, result);
        });
    }

    fn submit_refusal(&self) -> Option<&'static str> {
        let state = self.view();
        if state.restoring {
            Some("Session restoration is in progress; retry shortly.")
        } else if state.blue_restore_blocked {
            Some(
                "Blue session restore is blocked. Use /resume to retry or /new to start a fresh conversation.",
            )
        } else if state.is_controlled() {
            Some(
                "Mode switch or run control operation in progress. Send this message again after it finishes.",
            )
        } else {
            None
        }
    }

    /// Interrupt rather than roll back, so the next message sees prior results.
    fn leave_paused_run(self: &Rc<Self>) {
        let (thread, run) = self.update(|state| {
            state.active_question = None;
            (state.thread_id.clone(), state.run_id.take())
        });
        if let (Some(thread), Some(run)) = (thread, run) {
            let cancel =
                self.client
                    .cancel_run(&thread, &run, false, "interrupt", AbortSignal::default());
            // Best effort: the new message supersedes the paused run anyway.
            tokio::task::spawn_local(async move { drop(cancel.await) });
        }
    }

    async fn run_message(
        self: &Rc<Self>,
        run: &AbortController,
        assistant: &str,
        message: &str,
    ) -> Result<()> {
        let prepared = match self.check_run(assistant).await {
            Ok(prepared) => prepared,
            Err(_) if run.is_aborted() => return Ok(()),
            Err(error) => {
                self.fail_before_run(run, error.message);
                return Ok(());
            }
        };
        if self.view().thread_id.is_none() && !self.create_thread(run, assistant, message).await {
            return Ok(());
        }
        if run.is_aborted() {
            return Ok(());
        }
        self.update(|state| {
            state.budget_usage = None;
            state.runtime_status = None;
            state.active_agent = Some(assistant.into());
        });
        self.begin_streaming();
        let mut input = Map::new();
        input.insert(
            "messages".into(),
            json!([{ "role": "user", "content": message }]),
        );
        if prepared.purpose != RolePurpose::Intake {
            input.extend(self.model_fields()?);
        }
        let payload = RunPayload {
            input: Some(Value::Object(input)),
            config: config(prepared.configurable),
            signal: run.signal(),
            ..RunPayload::default()
        };
        self.stream(run, assistant, payload).await;
        Ok(())
    }

    fn fail_before_run(self: &Rc<Self>, run: &AbortController, message: String) {
        self.report(message);
        self.handle_stream_complete(run, false);
    }

    /// Create the thread, retrying while the server loads its graphs. False when
    /// the run must not continue.
    async fn create_thread(
        self: &Rc<Self>,
        run: &AbortController,
        assistant: &str,
        title: &str,
    ) -> bool {
        for attempt in 1..=CREATE_ATTEMPTS {
            if run.is_aborted() {
                return false;
            }
            let workspace = self.view().workspace.clone();
            let metadata = thread_metadata(&self.host, assistant, title, &workspace);
            let created = self.client.create_thread(metadata).await;
            if run.is_aborted() {
                return false;
            }
            match created {
                Ok(thread) => {
                    self.update(|state| state.thread_id = Some(js::string(&thread["thread_id"])));
                    return true;
                }
                Err(error) if attempt == CREATE_ATTEMPTS => {
                    self.fail_before_run(run, format!("Connection failed: {}", error.message));
                }
                Err(_) => tokio::time::sleep(CREATE_RETRY).await,
            }
        }
        false
    }

    /// Re-check prerequisites for a paused run; a refusal keeps it paused.
    async fn prepare_resume(&self, run: &AbortController) -> Option<Prepared> {
        let assistant = self.view().thread_assistant.clone();
        let checked = self.check_run(&assistant).await;
        if run.is_aborted() {
            return None;
        }
        match checked {
            Ok(prepared) => Some(prepared),
            Err(error) => {
                self.report(error.message);
                self.update(|state| state.abort = None);
                None
            }
        }
    }

    /// Skip messages the checkpoint already holds. The current count is good
    /// enough when it cannot be read.
    async fn sync_message_count(&self, run: &AbortController) {
        let thread = self.view().thread_id.clone().unwrap_or_default();
        let state = self.client.get_state(&thread, AbortSignal::default()).await;
        let count = state
            .ok()
            .and_then(|state| state["values"]["messages"].as_array().map(Vec::len));
        if let Some(count) = count.filter(|_| !run.is_aborted()) {
            self.update(|state| state.last_count = count);
        }
    }

    async fn send_resume(
        self: &Rc<Self>,
        run: &AbortController,
        value: Value,
        prepared: Prepared,
    ) -> Result<()> {
        self.begin_streaming();
        let mut command = Map::new();
        command.insert("resume".into(), value);
        if prepared.purpose != RolePurpose::Intake {
            match self.model_fields() {
                Ok(fields) => command.insert("update".into(), Value::Object(fields)),
                Err(error) => {
                    self.update(|state| state.error = Some(error.message));
                    self.handle_stream_complete(run, false);
                    return Ok(());
                }
            };
        }
        let payload = RunPayload {
            command: Some(Value::Object(command)),
            config: config(prepared.configurable),
            signal: run.signal(),
            ..RunPayload::default()
        };
        let assistant = self.view().thread_assistant.clone();
        self.stream(run, &assistant, payload).await;
        Ok(())
    }

    /// Start a local operation on the paused run.
    fn begin_resume(&self) -> AbortController {
        let run = AbortController::default();
        self.update(|state| {
            state.abort = Some(run.clone());
            state.error = None;
        });
        run
    }

    /// Answer the pending question with one value or a list of choices.
    pub fn answer_question(self: &Rc<Self>, value: Value) {
        let question = {
            let state = self.view();
            if state.is_controlled() || state.abort.is_some() {
                return;
            }
            state.active_question.clone()
        };
        self.update(|state| state.ready = None);
        let Some(question) = question else { return };
        if self.view().thread_id.is_none() {
            self.add_system_event("No active thread — cannot resume.");
            self.update(|state| state.run_state = RunState::Idle);
            return;
        }
        let run = self.begin_resume();
        let agent = self.clone();
        tokio::task::spawn_local(async move {
            let result = agent.run_answer(&run, value, question).await;
            agent.finish_task(&run, result);
        });
    }

    async fn run_answer(
        self: &Rc<Self>,
        run: &AbortController,
        value: Value,
        question: ActiveQuestion,
    ) -> Result<()> {
        let Some(prepared) = self.prepare_resume(run).await else {
            return Ok(());
        };
        self.sync_message_count(run).await;
        if run.is_aborted() {
            return Ok(());
        }
        let display = match value.as_array() {
            Some(values) => values.iter().map(js::string).collect::<Vec<_>>().join(", "),
            None => js::string(&value),
        };
        let assistant = self.view().thread_assistant.clone();
        self.add_event(AgentEvent {
            subagent: Some(assistant),
            source_id: Some(question.source_id.clone()),
            ..AgentEvent::new(EventKind::AskUserAnswer, display)
        });
        self.update(|state| {
            if !question.source_id.is_empty() {
                state.asked.insert(question.source_id);
            }
            state.active_question = None;
        });
        self.send_resume(run, value, prepared).await
    }

    /// Continue the paused run, or open the session named by `value`.
    pub fn resume(self: &Rc<Self>, value: Option<&str>, restore_session: bool) {
        let (paused, has_thread) = {
            let state = self.view();
            if state.is_controlled() || state.abort.is_some() || state.restoring {
                return;
            }
            (
                state.run_state == RunState::Paused,
                state.thread_id.is_some(),
            )
        };
        self.update(|state| state.ready = None);
        if paused && has_thread && !restore_session {
            let run = self.begin_resume();
            let (agent, value) = (self.clone(), value.map(String::from));
            tokio::task::spawn_local(async move {
                let result = agent.run_resume(&run, value).await;
                agent.finish_task(&run, result);
            });
            return;
        }
        let idle = self.view().run_state == RunState::Idle;
        match value.filter(|value| !value.is_empty() && (idle || (restore_session && paused))) {
            Some(thread) => self.open_session(thread, has_thread),
            None => self.add_system_event("Nothing to resume."),
        }
    }

    async fn run_resume(
        self: &Rc<Self>,
        run: &AbortController,
        value: Option<String>,
    ) -> Result<()> {
        let Some(prepared) = self.prepare_resume(run).await else {
            return Ok(());
        };
        if let Some(message) = value.as_ref().filter(|value| !value.is_empty()) {
            self.add_event(AgentEvent::new(EventKind::User, message.clone()));
        }
        self.add_system_event("Resuming from checkpoint...");
        self.sync_message_count(run).await;
        if run.is_aborted() {
            return Ok(());
        }
        self.update(|state| state.active_agent = Some(state.thread_assistant.clone()));
        self.send_resume(run, value.map_or(Value::Bool(true), Value::from), prepared)
            .await
    }
}

fn config(configurable: Option<Value>) -> Option<Value> {
    configurable.map(|configurable| json!({ "configurable": configurable }))
}
