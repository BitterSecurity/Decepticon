//! Chooses the renderer for a conversation event.

use super::messages::{self, error, tool_call};
use super::{Look, bash_result::bash_result};
use crate::types::{AgentEvent, EventKind};
use crate::ui::{Level, Node, draw, row};
use crate::utils::format::arg_text;
use crate::utils::terminal_text::terminal_text;

/// `None` for events that are not shown on their own.
pub fn event_item(event: &AgentEvent, look: &Look) -> Option<Node> {
    let content = terminal_text(&event.content);
    let node = match event.kind {
        EventKind::User => messages::user(&content, look),
        EventKind::BashResult => {
            let command = event
                .tool_args
                .as_ref()
                .and_then(|args| arg_text(args, "command"))
                .unwrap_or_default();
            row()
                .margin_top(1)
                .child(bash_result(&command, &content, event.status, look))
        }
        EventKind::ToolResult => match error::parse_structured(&content) {
            Some(_) => error::error_message(&content, false, look),
            None => return tool_call::tool_call(event, &content, look),
        },
        EventKind::Delegate => {
            let agent = event.subagent.as_deref().unwrap_or("unknown");
            messages::delegate(agent, &content, look)
        }
        EventKind::AiMessage => messages::ai(&content, false, look),
        EventKind::System => messages::system(&content),
        EventKind::AskUserQuestion => match &event.question {
            Some(question) => messages::question(&question.header, &question.question),
            None => messages::question("", &content),
        },
        EventKind::AskUserAnswer => messages::answer(&content),
        EventKind::BackgroundComplete => {
            messages::background(&event.background.clone().unwrap_or_default(), &content)
        }
        EventKind::SubagentStart | EventKind::SubagentEnd => return None,
    };
    Some(node.into())
}

/// The drawn lines of an event at a fixed width.
pub fn event_lines(event: &AgentEvent, look: &Look, columns: usize, level: Level) -> Vec<String> {
    match event_item(event, look) {
        Some(node) => draw(node, columns, level).lines(),
        None => vec![String::new()],
    }
}
