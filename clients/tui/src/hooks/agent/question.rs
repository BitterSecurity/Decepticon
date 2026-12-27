//! Operator questions raised by the running agent.

use serde_json::Value;

use super::events::{identify, options, text};
use super::{Agent, RunState};
use crate::js;
use crate::types::{ActiveQuestion, AgentEvent, EventKind};

impl Agent {
    /// Show a question once. The tool body runs again on resume and repeats the
    /// event with the same tool call id.
    pub(super) fn show_question(&self, data: &Value) {
        let source_id = text(data, "id").unwrap_or_default();
        if !source_id.is_empty() && !self.update(|state| state.asked.insert(source_id.clone())) {
            return;
        }
        let question = ActiveQuestion {
            source_id,
            question: text(data, "question").unwrap_or_default(),
            header: text(data, "header").unwrap_or_default(),
            options: options(data),
            multi_select: js::truthy(&data["multi_select"]),
            allow_other: js::truthy(&data["allow_other"]),
        };
        let event = AgentEvent {
            question: Some(question.clone()),
            ..AgentEvent::new(EventKind::AskUserQuestion, question.question.clone())
        };
        self.add_event(identify(event, data));
        self.update(|state| {
            state.pending_tool = None;
            state.active_question = Some(question);
            // The server pauses the run; show the picker without waiting for it.
            state.run_state = RunState::Paused;
        });
    }
}
