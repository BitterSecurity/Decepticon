//! Reads recorded properties back into the client's types.

use decepticon_tui::streaming::{SessionStatus, SubAgentSession};
use decepticon_tui::types::{
    ActiveQuestion, AgentEvent, AskUserOption, Background, EventKind, Status,
};
use decepticon_tui::utils::run_controls::{Compaction, RuntimeStatus};
use serde_json::Value;

pub fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().into()
}

fn given(value: &Value) -> Option<String> {
    value.as_str().map(str::to_owned)
}

fn kind(name: &str) -> EventKind {
    const KINDS: [EventKind; 11] = [
        EventKind::User,
        EventKind::ToolResult,
        EventKind::BashResult,
        EventKind::AiMessage,
        EventKind::Delegate,
        EventKind::System,
        EventKind::SubagentStart,
        EventKind::SubagentEnd,
        EventKind::AskUserQuestion,
        EventKind::AskUserAnswer,
        EventKind::BackgroundComplete,
    ];
    let found = KINDS.into_iter().find(|kind| kind.as_str() == name);
    found.unwrap_or_else(|| panic!("unknown event {name}"))
}

pub fn question(value: &Value) -> ActiveQuestion {
    let options = value["options"].as_array().into_iter().flatten();
    ActiveQuestion {
        source_id: text(&value["sourceId"]),
        question: text(&value["question"]),
        header: text(&value["header"]),
        options: options
            .map(|option| AskUserOption {
                label: text(&option["label"]),
                description: text(&option["description"]),
            })
            .collect(),
        multi_select: value["multiSelect"] == true,
        allow_other: value["allowOther"] == true,
    }
}

pub fn event(value: &Value) -> AgentEvent {
    let kind = kind(&text(&value["type"]));
    let background = (kind == EventKind::BackgroundComplete).then(|| Background {
        session: given(&value["session"]),
        command: given(&value["command"]),
        exit_code: value["exitCode"].as_f64(),
        elapsed: value["elapsed"].as_f64(),
    });
    AgentEvent {
        id: text(&value["id"]),
        tool_name: given(&value["toolName"]),
        tool_args: value["toolArgs"].as_object().cloned(),
        status: match value["status"].as_str() {
            Some("success") => Some(Status::Success),
            Some("error") => Some(Status::Error),
            _ => None,
        },
        subagent: given(&value["subagent"]),
        timestamp: value["timestamp"].as_i64().unwrap_or_default(),
        question: value["options"].is_array().then(|| question(value)),
        background,
        ..AgentEvent::new(kind, text(&value["content"]))
    }
}

pub fn events(props: &Value) -> Vec<AgentEvent> {
    let events = props["events"].as_array().expect("events");
    events.iter().map(event).collect()
}

pub fn session(value: &Value) -> SubAgentSession {
    let ids = value["eventIds"].as_array().expect("ids");
    SubAgentSession {
        id: text(&value["id"]),
        agent: text(&value["agent"]),
        description: text(&value["description"]),
        start_event_id: text(&value["startEventId"]),
        end_event_id: None,
        event_ids: ids.iter().map(text).collect(),
        tool_count: value["toolCount"].as_u64().expect("tools") as usize,
        start_time: value["startTime"].as_i64().expect("start"),
        end_time: value["endTime"].as_i64(),
        status: match value["status"].as_str() {
            Some("running") => SessionStatus::Running,
            Some("error") => SessionStatus::Error,
            _ => SessionStatus::Completed,
        },
    }
}

pub fn runtime(value: &Value) -> RuntimeStatus {
    RuntimeStatus {
        agent: text(&value["agent"]),
        route: text(&value["route"]),
        served_model: given(&value["servedModel"]),
        effort: text(&value["effort"]),
        context_tokens: value["contextTokens"].as_f64(),
        context_window: value["contextWindow"].as_f64(),
        estimated: value["estimated"] == true,
        autocompact: value["autocompact"].as_f64(),
        fallback_attempt: value["fallbackAttempt"].as_f64().unwrap_or_default(),
        compaction: match value["compaction"].as_str() {
            Some("checking") => Compaction::Checking,
            Some("checked") => Compaction::Checked,
            Some("skipped") => Compaction::Skipped,
            _ => Compaction::NotChecked,
        },
    }
}
