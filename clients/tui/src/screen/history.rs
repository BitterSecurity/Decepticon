//! Finished entries of the inline view, printed once above the live lines.

use std::collections::{HashMap, HashSet};

use crate::components::{Look, banner, event_item::event_item, messages, sessions::session_group};
use crate::streaming::{SessionStatus, SubAgentSession};
use crate::types::{AgentEvent, EventKind};
use crate::ui::{Level, Node, column, draw_static, row};
use crate::utils::group_events::{GroupedItem, format_tool_group, group_consecutive_tools};

/// How many entries were printed for which conversation.
#[derive(Debug, Default)]
pub struct History {
    conversation: String,
    printed: usize,
}

enum Entry<'a> {
    Banner,
    Item(GroupedItem<'a>),
    Session(&'a SubAgentSession),
}

fn is_boundary(event: &AgentEvent) -> bool {
    matches!(
        event.kind,
        EventKind::SubagentStart | EventKind::SubagentEnd
    )
}

/// Entries in the order they finished, which is the order of their events.
/// Times would not do: a tie or a changed clock would move printed entries.
fn entries<'a>(source: &'a Source<'_>, main: &[&'a AgentEvent]) -> Vec<Entry<'a>> {
    let places = source.events.iter().enumerate();
    let places: HashMap<&str, usize> = places
        .map(|(place, event)| (event.id.as_str(), place))
        .collect();
    let place = |id: &str| places.get(id).copied();
    let items = group_consecutive_tools(main).into_iter().map(|item| {
        let first = match &item {
            GroupedItem::Event(event) => Some(&event.id),
            GroupedItem::Group(group) => group.event_ids.first(),
        };
        (first.and_then(|id| place(id)), Entry::Item(item))
    });
    let sessions = source.sessions.iter();
    let finished = sessions.filter(|session| session.status != SessionStatus::Running);
    let finished = finished.map(|session| {
        let last = session.end_event_id.as_ref();
        let last = last.unwrap_or(&session.start_event_id);
        (place(last), Entry::Session(session))
    });
    let mut entries: Vec<_> = items.chain(finished).collect();
    entries.sort_by_key(|(place, _)| *place);
    let entries = entries.into_iter().map(|(_, entry)| entry);
    std::iter::once(Entry::Banner).chain(entries).collect()
}

/// What an entry is drawn from.
pub struct Source<'a> {
    pub conversation: String,
    pub version: &'a str,
    pub events: &'a [AgentEvent],
    pub sessions: &'a [SubAgentSession],
    pub look: Look,
    pub columns: usize,
    pub level: Level,
}

impl Source<'_> {
    fn node(&self, entry: &Entry<'_>, last_bash: Option<&str>) -> Option<Node> {
        Some(match entry {
            Entry::Banner => banner(self.version).into(),
            Entry::Session(session) => session_group(session, self.events, &self.look).into(),
            Entry::Item(GroupedItem::Group(group)) => {
                messages::tool_group(&format_tool_group(group), &self.look).into()
            }
            Entry::Item(GroupedItem::Event(event)) => {
                let look = Look {
                    expanded: Some(event.id.as_str()) == last_bash,
                    ..self.look
                };
                event_item(event, &look)?
            }
        })
    }
}

impl History {
    /// The lines of entries that were not printed yet, each with a line break.
    pub fn print(&mut self, source: &Source<'_>) -> String {
        if self.conversation != source.conversation {
            self.conversation.clone_from(&source.conversation);
            self.printed = 0;
        }
        let ids = source
            .sessions
            .iter()
            .flat_map(|session| &session.event_ids);
        let grouped: HashSet<&String> = ids.collect();
        let main: Vec<&AgentEvent> = source
            .events
            .iter()
            .filter(|event| !is_boundary(event) && !grouped.contains(&event.id))
            .collect();
        let bash = main
            .iter()
            .rev()
            .find(|event| event.kind == EventKind::BashResult);
        let bash = bash.map(|event| event.id.as_str());
        let entries = entries(source, &main);
        let new = entries.iter().skip(self.printed);
        let nodes: Vec<Node> = new
            .map(|entry| row().children(source.node(entry, bash)).into())
            .collect();
        self.printed = entries.len();
        if nodes.is_empty() {
            return String::new();
        }
        let lines = draw_static(column().children(nodes), source.columns, source.level).lines();
        let text = lines.join("\n") + "\n";
        if text == "\n" { String::new() } else { text }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::streaming::derive_sub_agent_sessions;

    fn event(id: &str, timestamp: i64, kind: EventKind, session: &str, text: &str) -> AgentEvent {
        AgentEvent {
            id: id.into(),
            timestamp,
            session_id: Some(session.into()),
            subagent: Some("recon".into()),
            status: Some(crate::types::Status::Success),
            ..AgentEvent::new(kind, text)
        }
    }

    fn print(history: &mut History, events: &[AgentEvent]) -> String {
        history.print(&Source {
            conversation: "0-decepticon".into(),
            version: "v1",
            events,
            sessions: &derive_sub_agent_sessions(events),
            look: Look::default(),
            columns: 120,
            level: Level::None,
        })
    }

    /// Ported from `REPL.sessions.test.tsx`.
    #[test]
    fn prints_each_session_once_whichever_completes_first() {
        for (first, second) in [("a", "b"), ("b", "a")] {
            let end = |time, session: &str| {
                event(
                    &format!("end-{session}"),
                    time,
                    EventKind::SubagentEnd,
                    session,
                    "",
                )
            };
            let mut events = vec![
                event("start-a", 1, EventKind::SubagentStart, "a", "LOCAL-A"),
                event("start-b", 2, EventKind::SubagentStart, "b", "LOCAL-B"),
                event("message-a", 3, EventKind::AiMessage, "a", "MESSAGE-A"),
                event("message-b", 4, EventKind::AiMessage, "b", "MESSAGE-B"),
            ];
            let mut history = History::default();
            let mut output = print(&mut history, &events);
            assert!(!output.contains("Done ("), "{output}");
            for (time, session) in [(5, first), (6, second)] {
                events.push(end(time, session));
                let added = print(&mut history, &events);
                assert_eq!(added.matches("Done (").count(), 1, "{added}");
                output += &added;
            }
            for text in ["MESSAGE-A", "MESSAGE-B"] {
                assert_eq!(output.matches(text).count(), 1, "{output}");
            }
            let place = |session: &str| output.find(&format!("MESSAGE-{}", session.to_uppercase()));
            assert!(place(first) < place(second), "{output}");
        }
    }

    /// Events can arrive within one millisecond, or while the clock is set back.
    #[test]
    fn a_session_stays_above_what_followed_it() {
        for time in [5, 4] {
            let mut history = History::default();
            let mut events = vec![
                event("start-a", 1, EventKind::SubagentStart, "a", "LOCAL-A"),
                event("end-a", 5, EventKind::SubagentEnd, "a", ""),
            ];
            let reply = AgentEvent {
                id: "reply".into(),
                timestamp: time,
                ..AgentEvent::new(EventKind::AiMessage, "REPLY")
            };
            let session = print(&mut history, &events);
            assert_eq!(session.matches("Done (").count(), 1, "{session}");
            events.push(reply);
            let added = print(&mut history, &events);
            assert!(!added.contains("Done ("), "{added}");
            assert!(added.contains("REPLY"), "{added}");
            let both = print(&mut History::default(), &events);
            assert!(both.find("Done (") < both.find("REPLY"), "{both}");
        }
    }
}
