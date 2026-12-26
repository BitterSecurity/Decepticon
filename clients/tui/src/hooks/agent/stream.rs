//! Applies a run's event stream to the conversation.

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;

use futures::StreamExt;
use serde_json::Value;

use super::events::text;
use super::state::Ready;
use super::{Agent, PendingTool, RunState};
use crate::api::{EventStream, JoinOptions, LiveMessageText, RecoverOptions, recover_stream};
use crate::error::Result;
use crate::js;
use crate::signal::AbortController;
use crate::streaming::{extract_text, strip_result_tags};
use crate::types::{AgentEvent, Args, EventKind, Status};
use crate::utils::run_controls::valid_model;

const LOST: &str = "\u{26a0}\u{fe0f} Connection to server lost. The run continues server-side. Use /resume and select this saved session to reconnect.";

/// How the run ended, shared with the reconnect decision.
#[derive(Default)]
pub(super) struct Outcome {
    /// The final assistant message arrived.
    pub completed: Cell<bool>,
    pub failed: Cell<bool>,
}

/// Accumulates across the snapshots of one run.
#[derive(Default)]
struct Reader {
    outcome: Rc<Outcome>,
    calls: HashMap<String, (String, Args)>,
    live: LiveMessageText,
    total: f64,
    prompt: f64,
    completion: f64,
}

impl Agent {
    /// Read the stream to its end. True when the run completed without error.
    pub(super) async fn process_stream(
        self: &Rc<Self>,
        stream: EventStream,
        run: &AbortController,
    ) -> Result<bool> {
        let ready = Ready::default();
        self.update(|state| {
            state.run_id = None;
            state.ready = Some(ready.clone());
            state.ready_on_end = Some(ready.clone());
        });
        let mut reader = Reader::default();
        let outcome = reader.outcome.clone();
        let mut events = recover_stream(stream, self.recover_options(run, outcome.clone()));
        while let Some(event) = events.next().await {
            if run.is_aborted() {
                break;
            }
            let event = event?;
            if event.event == "metadata" {
                if let Some(id) = text(&event.data, "run_id").filter(|id| !id.is_empty()) {
                    self.update(|state| state.run_id = Some(id));
                    ready.open();
                }
                continue;
            }
            // A pending hard cancel only needs the run ID; keep reading for it.
            if !self.view().is_cancelling(run) {
                self.apply(&event.event, &event.data, &mut reader);
            }
        }
        if run.is_aborted() || self.view().is_cancelling(run) {
            return Ok(false);
        }
        self.report_lost_connection(&outcome);
        Ok(outcome.completed.get() && !outcome.failed.get())
    }

    fn recover_options(
        self: &Rc<Self>,
        run: &AbortController,
        outcome: Rc<Outcome>,
    ) -> RecoverOptions {
        let (agent, controller) = (self.clone(), run.clone());
        let can_reconnect = move || {
            let state = agent.view();
            !controller.is_aborted()
                && !state.is_cancelling(&controller)
                && !outcome.completed.get()
                && !outcome.failed.get()
                && state.active_question.is_none()
                && state.thread_id.is_some()
                && state.run_id.is_some()
        };
        let (agent, controller) = (self.clone(), run.clone());
        let reconnect = move |last_event_id| {
            let (thread, id) = {
                let state = agent.view();
                (
                    state.thread_id.clone().unwrap_or_default(),
                    state.run_id.clone().unwrap_or_default(),
                )
            };
            agent.client.join_stream(
                &thread,
                &id,
                JoinOptions {
                    last_event_id,
                    signal: controller.signal(),
                },
            )
        };
        RecoverOptions {
            can_reconnect: Box::new(can_reconnect),
            reconnect: Box::new(reconnect),
            on_reconnect: self.reconnect_notice(
                run,
                RunState::Connecting,
                "Reconnecting to the existing run…",
            ),
            on_recovered: self.reconnect_notice(
                run,
                RunState::Streaming,
                "Reconnected to the existing run.",
            ),
        }
    }

    fn reconnect_notice(
        self: &Rc<Self>,
        run: &AbortController,
        next: RunState,
        notice: &'static str,
    ) -> Box<dyn Fn()> {
        let (agent, run) = (self.clone(), run.clone());
        Box::new(move || {
            if run.is_aborted() || agent.view().is_cancelling(&run) {
                return;
            }
            agent.update(|state| state.run_state = next);
            agent.add_system_event(notice);
        })
    }

    /// A pending question also ends the stream, but the run is only paused.
    fn report_lost_connection(&self, outcome: &Outcome) {
        let expected = {
            let state = self.view();
            state.active_question.is_some() || state.interrupting.is_some() || state.switching
        };
        if !outcome.completed.get() && !outcome.failed.get() && !expected {
            self.add_system_event(LOST);
            self.update(|state| state.run_state = RunState::Idle);
        }
    }

    fn apply(&self, event: &str, data: &Value, reader: &mut Reader) {
        match event {
            "error" => {
                let message = match data {
                    Value::String(message) => message.clone(),
                    data => text(data, "message")
                        .or_else(|| text(data, "error"))
                        .unwrap_or_else(|| "Server error".into()),
                };
                self.update(|state| state.error = Some(message));
                reader.outcome.failed.set(true);
            }
            "custom" if data.get("type").is_some() => self.handle_custom(data, &reader.outcome),
            "custom" => {}
            // The interrupt payload is the fallback for a lost question event.
            "updates" => {
                let interrupts = data["__interrupt__"]
                    .as_array()
                    .map(Vec::as_slice)
                    .unwrap_or_default();
                for value in interrupts.iter().map(|interrupt| &interrupt["value"]) {
                    if value["type"] == "ask_user_question" {
                        self.handle_custom(value, &reader.outcome);
                    }
                }
            }
            _ => match reader.live.update(event, data) {
                Some(live) => self.update(|state| state.streaming_text = live),
                None if event == "values" => self.apply_values(data, reader),
                None => {}
            },
        }
    }

    /// Append the messages that are new since the last snapshot.
    fn apply_values(&self, data: &Value, reader: &mut Reader) {
        let messages = data["messages"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        let live = reader.live.finalize(messages);
        let seen = self.update(|state| {
            state.streaming_text = live;
            std::mem::replace(&mut state.last_count, messages.len())
        });
        for message in messages.iter().skip(seen) {
            match message["type"].as_str() {
                Some("ai") => self.apply_assistant(message, reader),
                Some("tool") => self.apply_tool(message, reader),
                _ => {}
            }
        }
    }

    fn apply_assistant(&self, message: &Value, reader: &mut Reader) {
        self.record_usage(&message["response_metadata"], reader);
        let content = strip_result_tags(&extract_text(&message["content"]));
        if !content.is_empty() {
            self.add_event(AgentEvent::new(EventKind::AiMessage, content.clone()));
        }
        let invalid = message["invalid_tool_calls"]
            .as_array()
            .is_some_and(|calls| !calls.is_empty());
        if invalid {
            self.add_system_event(&format!(
                "The model returned invalid tool calls. Inspect the model response format.{}",
                self.run_reference()
            ));
        }
        let calls = message["tool_calls"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        for call in calls {
            self.apply_tool_call(call, reader);
        }
        if calls.is_empty() {
            self.update(|state| state.pending_tool = None);
            reader.outcome.completed.set(true);
            if content.is_empty() && !invalid {
                self.report_empty_response(&message["response_metadata"]);
            }
        }
    }

    fn run_reference(&self) -> String {
        self.view()
            .run_id
            .as_ref()
            .map(|id| format!(" Run: {id}."))
            .unwrap_or_default()
    }

    fn record_usage(&self, metadata: &Value, reader: &mut Reader) {
        let served = text(metadata, "model_name").or_else(|| text(metadata, "model"));
        let usage = &metadata["token_usage"];
        let count = |name: &str| usage[name].as_f64().unwrap_or_default();
        reader.total += count("total_tokens");
        reader.prompt += count("prompt_tokens");
        reader.completion += count("completion_tokens");
        self.update(|state| {
            if let Some(status) = &mut state.runtime_status {
                if let Some(model) = served.filter(|model| valid_model(model)) {
                    status.served_model = Some(model);
                }
                if let Some(tokens) = usage["prompt_tokens"]
                    .as_f64()
                    .filter(|tokens| *tokens >= 0.0)
                {
                    status.context_tokens = Some(tokens);
                    status.estimated = false;
                }
            }
            if let Some(stats) = state.stream_stats.as_mut().filter(|_| js::truthy(usage)) {
                stats.total_tokens = reader.total;
                stats.prompt_tokens = reader.prompt;
                stats.completion_tokens = reader.completion;
            }
        });
    }

    fn apply_tool_call(&self, call: &Value, reader: &mut Reader) {
        let name = text(call, "name").unwrap_or_default();
        let args = call["args"].as_object().cloned().unwrap_or_default();
        reader
            .calls
            .insert(js::string(&call["id"]), (name.clone(), args.clone()));
        if name != "task" {
            self.update(|state| state.pending_tool = Some(PendingTool { name, args }));
            return;
        }
        self.add_event(AgentEvent {
            subagent: Some(text(&call["args"], "subagent_type").unwrap_or_default()),
            ..AgentEvent::new(
                EventKind::Delegate,
                text(&call["args"], "description").unwrap_or_default(),
            )
        });
    }

    fn report_empty_response(&self, metadata: &Value) {
        let reason = text(metadata, "finish_reason").or_else(|| text(metadata, "stop_reason"));
        let diagnosis = match reason.as_deref() {
            Some("length" | "max_tokens") => {
                "The provider reported an output token limit with no displayable text or tool calls."
            }
            Some("content_filter") => {
                "The provider reported a content filter with no displayable text or tool calls."
            }
            _ => "The model returned no displayable text or tool calls; the cause is unknown.",
        };
        self.add_system_event(&format!(
            "{diagnosis}{} Inspect the server and model logs for this run.",
            self.run_reference()
        ));
    }

    fn apply_tool(&self, message: &Value, reader: &Reader) {
        let call = reader
            .calls
            .get(&text(message, "tool_call_id").unwrap_or_default());
        let name = text(message, "name")
            .or_else(|| call.map(|(name, _)| name.clone()))
            .unwrap_or_default();
        self.update(|state| state.pending_tool = None);
        // Sub-agent events already showed this dispatch.
        if name == "task" {
            return;
        }
        let kind = if name == "bash" {
            EventKind::BashResult
        } else {
            EventKind::ToolResult
        };
        let failed = message["status"] == "error";
        self.add_event(AgentEvent {
            tool_name: Some(name),
            tool_args: Some(call.map(|(_, args)| args.clone()).unwrap_or_default()),
            status: Some(if failed {
                Status::Error
            } else {
                Status::Success
            }),
            ..AgentEvent::new(kind, extract_text(&message["content"]))
        });
    }
}
