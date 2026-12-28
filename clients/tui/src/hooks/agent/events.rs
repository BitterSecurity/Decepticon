//! Custom events emitted by the server's agents and middleware.

use serde_json::Value;

use super::stream::Outcome;
use super::{Agent, BudgetUsage, PendingTool};
use crate::js;
use crate::types::{AgentEvent, Args, AskUserOption, Background, EventKind, Status};
use crate::utils::run_controls::runtime_event;

const RUNTIME_EVENTS: [&str; 5] = [
    "runtime_status",
    "model_fallback_engaged",
    "compact.start",
    "compact.end",
    "summarization_skipped",
];

/// A member as text; `null` and missing are `None`.
pub(super) fn text(data: &Value, name: &str) -> Option<String> {
    data.get(name)
        .filter(|value| !value.is_null())
        .map(js::string)
}

fn args(data: &Value) -> Args {
    data["args"].as_object().cloned().unwrap_or_default()
}

fn status(failed: bool) -> Option<Status> {
    Some(if failed {
        Status::Error
    } else {
        Status::Success
    })
}

impl Agent {
    pub(super) fn handle_custom(&self, data: &Value, outcome: &Outcome) {
        let kind = data["type"].as_str().unwrap_or_default();
        if RUNTIME_EVENTS.contains(&kind) {
            self.update(|state| {
                state.runtime_status = runtime_event(state.runtime_status.take(), kind, data)
            });
            if kind == "summarization_skipped" {
                self.add_system_event(
                    "Automatic compaction was skipped; context was not reduced on this turn.",
                );
            }
            return;
        }
        match kind {
            "budget_warning" | "budget_usage" | "budget_exceeded" => {
                self.handle_budget(kind, data, outcome)
            }
            "budget_spend_untracked" => {
                outcome.failed.set(true);
                self.add_system_event(
                    "The selected route cannot verify spend for the configured cap; model execution is blocked.",
                );
            }
            "ask_user_question" => self.show_question(data),
            _ => self.handle_delegated(kind, data),
        }
    }

    fn handle_budget(&self, kind: &str, data: &Value, outcome: &Outcome) {
        let number = |name: &str| data[name].as_f64();
        let (Some(spent), Some(cap), Some(pct)) =
            (number("spent_usd"), number("cap_usd"), number("used_pct"))
        else {
            return;
        };
        if kind == "budget_exceeded" {
            outcome.failed.set(true);
            self.add_system_event(
                "The configured budget cap was reached; model execution is blocked.",
            );
        }
        self.update(|state| state.budget_usage = Some(BudgetUsage { spent, cap, pct }));
    }

    fn handle_delegated(&self, kind: &str, data: &Value) {
        let agent = text(data, "agent");
        let add = |event: AgentEvent| self.add_event(identify(event, data));
        match kind {
            "subagent_start" => {
                let name = agent.clone().unwrap_or_else(|| "undefined".into());
                self.update(|state| state.active_agent = agent);
                let prompt = text(data, "prompt").unwrap_or_else(|| format!("Starting {name}"));
                add(AgentEvent::new(EventKind::SubagentStart, prompt));
            }
            "subagent_tool_call" => {
                let tool = PendingTool {
                    name: text(data, "tool").unwrap_or_default(),
                    args: args(data),
                };
                self.update(|state| state.pending_tool = Some(tool));
            }
            "subagent_tool_result" => {
                self.update(|state| state.pending_tool = None);
                add(tool_result(data));
            }
            "subagent_message" => {
                add(AgentEvent::new(
                    EventKind::AiMessage,
                    text(data, "text").unwrap_or_default(),
                ));
            }
            "subagent_end" => {
                add(subagent_end(data));
                self.update(|state| {
                    state.active_agent = Some(state.thread_assistant.clone());
                    state.pending_tool = None;
                });
            }
            "background_complete" => add(background_complete(data)),
            "planning_draft_ready" => add(AgentEvent::new(
                EventKind::System,
                "Planning draft ready for review. Plan remains active; use /mode red after reviewing the documents.",
            )),
            "engagement_ready" => add(AgentEvent::new(
                EventKind::System,
                "Planning complete. Review the scope, then use /mode red to start Red explicitly.",
            )),
            _ => {}
        }
    }
}

/// Attach the invocation identity. A malformed identity stays visible but never
/// joins a session: neither a tagged one nor the legacy untagged one.
pub(super) fn identify(mut event: AgentEvent, data: &Value) -> AgentEvent {
    let session = data.get("session_id");
    let tagged = session
        .and_then(Value::as_str)
        .filter(|id| !js::trim(id).is_empty());
    if session.is_none() || tagged.is_some() {
        event.subagent = text(data, "agent");
        event.session_id = tagged.map(Into::into);
    }
    event
}

fn tool_result(data: &Value) -> AgentEvent {
    let bash = data["tool"] == "bash";
    let kind = if bash {
        EventKind::BashResult
    } else {
        EventKind::ToolResult
    };
    AgentEvent {
        tool_name: Some(text(data, "tool").unwrap_or_default()),
        tool_args: Some(args(data)),
        status: status(data["status"] == "error"),
        ..AgentEvent::new(kind, text(data, "content").unwrap_or_default())
    }
}

fn subagent_end(data: &Value) -> AgentEvent {
    let elapsed = data["elapsed"].as_f64().filter(|elapsed| *elapsed != 0.0);
    let content = elapsed.map_or_else(
        || "Completed".into(),
        |elapsed| format!("Completed ({}s)", js::number((elapsed / 1000.0).floor())),
    );
    AgentEvent {
        status: status(js::truthy(&data["error"])),
        ..AgentEvent::new(EventKind::SubagentEnd, content)
    }
}

/// The server also adds the output to the conversation; this only shows it.
fn background_complete(data: &Value) -> AgentEvent {
    let exit = &data["exit_code"];
    AgentEvent {
        background: Some(Background {
            session: text(data, "session"),
            command: text(data, "command"),
            exit_code: exit.as_f64(),
            elapsed: data["elapsed"].as_f64(),
        }),
        status: status(!exit.is_null() && exit.as_f64() != Some(0.0)),
        ..AgentEvent::new(
            EventKind::BackgroundComplete,
            text(data, "content").unwrap_or_default(),
        )
    }
}

pub(super) fn options(data: &Value) -> Vec<AskUserOption> {
    let options = data["options"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    options
        .iter()
        .map(|option| AskUserOption {
            label: text(option, "label").unwrap_or_default(),
            description: text(option, "description").unwrap_or_default(),
        })
        .collect()
}
