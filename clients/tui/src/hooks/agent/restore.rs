//! Reopening saved sessions at startup and from the picker.

use std::rc::Rc;

use serde_json::Value;

use super::state::RESTORE_ERROR;
use super::{Agent, RunState};
use crate::error::Result;
use crate::js;
use crate::signal::AbortSignal;
use crate::streaming::{extract_text, strip_result_tags};
use crate::types::{AgentEvent, EventKind};
use crate::utils::session_question::restored_question;
use crate::utils::thread_store::{
    ThreadEntry, load_thread_by_index, touch_thread, validate_thread,
};

pub(super) fn messages(state: &Value) -> &[Value] {
    state["values"]["messages"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
}

impl Agent {
    /// The visible conversation of a checkpoint.
    pub(super) fn restored_events(&self, state: &Value) -> Vec<AgentEvent> {
        messages(state)
            .iter()
            .filter(|message| message["additional_kwargs"]["decepticon_internal"] != true)
            .filter_map(|message| {
                let kind = match message["type"].as_str()? {
                    "human" => EventKind::User,
                    "ai" => EventKind::AiMessage,
                    _ => return None,
                };
                let content = strip_result_tags(&extract_text(&message["content"]));
                (!content.is_empty()).then(|| AgentEvent {
                    id: self.host.next_event_id(),
                    timestamp: js::now_ms(),
                    restored: true,
                    ..AgentEvent::new(kind, content)
                })
            })
            .collect()
    }

    /// Reopen the session requested at launch. Call once after creation.
    pub fn start(self: &Rc<Self>) {
        let agent = self.clone();
        tokio::task::spawn_local(async move {
            let result = agent.restore_at_startup().await;
            if agent.view().disposed {
                return;
            }
            agent.update(|state| {
                if let Err(error) = result {
                    state.thread_id = None;
                    state.error = Some(format!("{RESTORE_ERROR}{}", error.message));
                }
                state.restoring = false;
            });
        });
    }

    async fn restore_at_startup(&self) -> Result<()> {
        let latest = async || {
            Ok(load_thread_by_index(&self.host, 0)
                .await?
                .map(|entry| entry.thread_id))
        };
        let candidate = match &self.env_thread_id {
            Some(id) => Some(id.clone()),
            None if self.resume_thread => latest().await?,
            None => None,
        };
        let Some(candidate) = candidate.filter(|id| !id.is_empty()) else {
            return Ok(());
        };
        let saved = validate_thread(&self.host, &candidate, AbortSignal::default()).await?;
        if self.view().disposed {
            return Ok(());
        }
        self.update(|state| state.blue_restore_blocked = saved.assistant_id == "autobot");
        self.assert_saved_available(&saved.assistant_id).await?;
        let checkpoint = self
            .client
            .get_state(&candidate, AbortSignal::default())
            .await?;
        if self.view().disposed {
            return Ok(());
        }
        let events = self.restored_events(&checkpoint);
        self.update(|state| {
            state.last_count = messages(&checkpoint).len();
            state.set_events(events);
            state.active_question = restored_question(&checkpoint);
            if state.active_question.is_some() {
                state.run_state = RunState::Paused;
            }
        });
        self.adopt(saved);
        self.update(|state| state.blue_restore_blocked = false);
        Ok(())
    }

    fn adopt(&self, saved: ThreadEntry) {
        let workspace = saved
            .workspace_path
            .unwrap_or_else(|| self.host.runtime_workspace());
        self.host.set_assistant_override(&saved.assistant_id);
        self.update(|state| {
            state.thread_id = Some(saved.thread_id);
            state.workspace = workspace;
            state.select(&saved.assistant_id);
        });
    }

    /// Replace the conversation with a saved session.
    pub(super) fn open_session(self: &Rc<Self>, thread: &str, had_thread: bool) {
        if !self.view().queued.is_empty() {
            self.add_system_event("Handle waiting messages with /queue before switching sessions.");
            return;
        }
        self.update(|state| state.restoring = true);
        let (agent, thread) = (self.clone(), thread.to_owned());
        tokio::task::spawn_local(async move {
            let notice = match agent.load_session(&thread, had_thread).await {
                Ok(()) => "Session restored. Send a message to continue.".into(),
                Err(error) => format!("Could not restore this session: {}", error.message),
            };
            agent.add_system_event(&notice);
            agent.update(|state| state.restoring = false);
        });
    }

    async fn load_session(&self, thread: &str, had_thread: bool) -> Result<()> {
        let mut saved = validate_thread(&self.host, thread, AbortSignal::default()).await?;
        if !had_thread && saved.assistant_id == "autobot" {
            self.update(|state| state.blue_restore_blocked = true);
        }
        self.assert_saved_available(&saved.assistant_id).await?;
        let checkpoint = self
            .client
            .get_state(thread, AbortSignal::default())
            .await?;
        self.update(|state| {
            state.set_events(Vec::new());
            state.run_id = None;
            state.runtime_status = None;
            state.budget_usage = None;
            state.active_question = restored_question(&checkpoint);
            let paused = state.active_question.is_some();
            state.run_state = if paused {
                RunState::Paused
            } else {
                RunState::Idle
            };
        });
        saved.thread_id = thread.into();
        self.adopt(saved);
        self.update(super::AgentState::clear_blue_restore_block);
        if let Err(error) = touch_thread(&self.host, thread).await {
            self.add_system_event(&format!(
                "Session timestamp could not be saved: {}",
                error.message
            ));
        }
        self.update(|state| state.last_count = messages(&checkpoint).len());
        // Unlike startup restoration, this shows internal messages too.
        for message in messages(&checkpoint) {
            let text = extract_text(&message["content"]);
            let (kind, text) = match message["type"].as_str() {
                Some("human") => (EventKind::User, text),
                Some("ai") => (EventKind::AiMessage, strip_result_tags(&text)),
                _ => continue,
            };
            if !text.is_empty() {
                self.add_event(AgentEvent::new(kind, text));
            }
        }
        Ok(())
    }
}
