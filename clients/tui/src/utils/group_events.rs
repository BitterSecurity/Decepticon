//! Collapses runs of three or more read and search results in the prompt view.

use crate::types::{AgentEvent, EventKind};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolGroup {
    pub id: String,
    pub search_count: usize,
    pub read_count: usize,
    pub timestamp: i64,
    pub event_ids: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum GroupedItem<'a> {
    Event(&'a AgentEvent),
    Group(ToolGroup),
}

fn is_search(event: &AgentEvent) -> bool {
    event.kind == EventKind::ToolResult
        && matches!(event.tool_name.as_deref(), Some("grep" | "glob" | "ls"))
}

fn is_read(event: &AgentEvent) -> bool {
    event.kind == EventKind::ToolResult && event.tool_name.as_deref() == Some("read_file")
}

pub fn group_consecutive_tools<'a>(events: &[&'a AgentEvent]) -> Vec<GroupedItem<'a>> {
    let mut items = Vec::new();
    let mut rest = events;
    while let Some(first) = rest.first() {
        let run = rest
            .iter()
            .take_while(|event| is_search(event) || is_read(event))
            .count();
        let (head, tail) = rest.split_at(run.max(1));
        if run >= 3 {
            items.push(GroupedItem::Group(ToolGroup {
                id: format!("group-{}", first.id),
                search_count: head.iter().filter(|event| is_search(event)).count(),
                read_count: head.iter().filter(|event| is_read(event)).count(),
                timestamp: first.timestamp,
                event_ids: head.iter().map(|event| event.id.clone()).collect(),
            }));
        } else {
            items.extend(head.iter().map(|event| GroupedItem::Event(event)));
        }
        rest = tail;
    }
    items
}

pub fn format_tool_group(group: &ToolGroup) -> String {
    let mut parts = Vec::new();
    if group.search_count > 0 {
        let plural = if group.search_count == 1 { "" } else { "es" };
        parts.push(format!("{} search{plural}", group.search_count));
    }
    if group.read_count > 0 {
        let plural = if group.read_count == 1 { "" } else { "s" };
        parts.push(format!("{} read{plural}", group.read_count));
    }
    parts.join(" · ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool(name: &str) -> AgentEvent {
        AgentEvent {
            id: name.into(),
            tool_name: Some(name.into()),
            ..AgentEvent::new(EventKind::ToolResult, "")
        }
    }

    #[test]
    fn groups_three_or_more_consecutive_reads_and_searches() {
        let events = ["grep", "read_file", "ls", "bash", "glob", "read_file"].map(tool);
        let items = group_consecutive_tools(&events.iter().collect::<Vec<_>>());
        assert_eq!(items.len(), 4);
        let GroupedItem::Group(group) = &items[0] else {
            panic!("expected a group")
        };
        assert_eq!(
            (group.id.as_str(), group.event_ids.len()),
            ("group-grep", 3)
        );
        assert_eq!(format_tool_group(group), "2 searches · 1 read");
        assert_eq!(items[1], GroupedItem::Event(&events[3]));
    }
}
