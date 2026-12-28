//! Sub-agent activity: a compact summary, or every event in the transcript.

use std::collections::HashSet;

use super::event_item::event_item;
use super::{Look, count, dim, entry, plain, tinted};
use crate::js;
use crate::streaming::{SessionStatus, SubAgentSession};
use crate::types::{AgentEvent, EventKind};
use crate::ui::{BoxNode, Text, column, text};
use crate::utils::format::{compact_tool_line, format_duration};
use crate::utils::theme::{
    ERROR, GLYPH_DOT, GLYPH_HOOK, GLYPH_SEP, MUTED, SUCCESS, TEXT, agent_color,
};

const MAX_RESPONSE_LINES: usize = 3;
const MAX_TOOL_LINES: usize = 6;

fn capitalize(name: &str) -> String {
    let first = name.chars().next().map(|ch| ch.to_uppercase().to_string());
    let rest = name.chars().skip(1);
    first.into_iter().chain(rest.map(String::from)).collect()
}

fn header(session: &SubAgentSession) -> Text {
    let (glyph, color) = match session.status {
        SessionStatus::Running => (GLYPH_DOT, MUTED),
        SessionStatus::Error => ("✗", ERROR),
        SessionStatus::Completed => (GLYPH_DOT, SUCCESS),
    };
    let description = session.description.split('\n').next().unwrap_or_default();
    let name = text(capitalize(&session.agent))
        .bold()
        .color(agent_color(&session.agent).unwrap_or(TEXT));
    plain(tinted(format!("{glyph} "), color))
        .span(name)
        .span(dim(format!("({description})")).italic())
}

fn footer(session: &SubAgentSession, now: i64) -> Text {
    let elapsed = format_duration(session.end_time.unwrap_or(now) - session.start_time);
    let stats = format!(
        "{}{GLYPH_SEP}{elapsed}",
        count(session.tool_count, "tool use")
    );
    if session.status == SessionStatus::Running {
        dim(format!("  {GLYPH_HOOK}  Running ({stats})")).italic()
    } else {
        dim(format!("  {GLYPH_HOOK}  Done ({stats})"))
    }
}

fn hook(content: &str) -> Text {
    dim(format!("  {GLYPH_HOOK}  {content}"))
}

fn indented(line: &str) -> Text {
    dim(format!("       {line}"))
}

/// One sub-agent run; `events` is the whole conversation.
pub fn session_group(session: &SubAgentSession, events: &[AgentEvent], look: &Look) -> BoxNode {
    let ids: HashSet<&str> = session.event_ids.iter().map(String::as_str).collect();
    let own: Vec<&AgentEvent> = events
        .iter()
        .filter(|event| ids.contains(event.id.as_str()))
        .collect();
    let node = entry().child(header(session));
    let node = if look.is_transcript() {
        full(node, session, &own, look)
    } else {
        compact(node, &own)
    };
    node.child(footer(session, look.now))
}

fn full(node: BoxNode, session: &SubAgentSession, events: &[&AgentEvent], look: &Look) -> BoxNode {
    let items = events.iter().filter_map(|event| event_item(event, look));
    node.child(hook("Prompt:"))
        .children(session.description.split('\n').map(indented))
        .child(column().margin_left(3).children(items))
}

fn compact(node: BoxNode, events: &[&AgentEvent]) -> BoxNode {
    let tools: Vec<&&AgentEvent> = events
        .iter()
        .filter(|event| matches!(event.kind, EventKind::ToolResult | EventKind::BashResult))
        .collect();
    let lines = tools.iter().take(MAX_TOOL_LINES).map(|event| {
        hook(&compact_tool_line(
            event.kind,
            event.tool_name.as_deref(),
            event.tool_args.as_ref(),
            event.status,
            &event.content,
        ))
    });
    let hidden = tools.len().saturating_sub(MAX_TOOL_LINES);
    let more = (hidden > 0).then(|| hook(&format!("... +{hidden} more")).italic());
    let node = node.children(lines).children(more);
    let response = events
        .iter()
        .rev()
        .find(|event| event.kind == EventKind::AiMessage && !js::trim(&event.content).is_empty());
    let Some(response) = response else {
        return node;
    };
    let lines: Vec<&str> = response.content.split('\n').collect();
    let cut = lines.len() > MAX_RESPONSE_LINES;
    node.child(hook("Response:"))
        .children(lines.into_iter().take(MAX_RESPONSE_LINES).map(indented))
        .children(cut.then(|| indented("...").italic()))
}

/// The sub-agents that are still running.
pub fn coordinator_panel(
    sessions: &[SubAgentSession],
    events: &[AgentEvent],
    look: &Look,
) -> Option<BoxNode> {
    let look = Look {
        screen: crate::types::ScreenMode::Prompt,
        ..*look
    };
    let groups: Vec<BoxNode> = sessions
        .iter()
        .filter(|session| session.status == SessionStatus::Running)
        .map(|session| session_group(session, events, &look))
        .collect();
    (!groups.is_empty()).then(|| column().children(groups))
}
