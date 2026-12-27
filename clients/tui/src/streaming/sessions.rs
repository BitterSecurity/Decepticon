//! Groups a flat event stream into sub-agent sessions.

use indexmap::IndexMap;

/// The event fields session derivation reads.
pub trait StreamEvent {
    fn id(&self) -> &str;
    fn kind(&self) -> &str;
    fn content(&self) -> &str;
    fn subagent(&self) -> Option<&str>;
    fn session_id(&self) -> Option<&str>;
    fn timestamp(&self) -> i64;
    fn failed(&self) -> bool;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionStatus {
    Running,
    Completed,
    Error,
}

/// One sub-agent execution derived from the event stream.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubAgentSession {
    pub id: String,
    pub agent: String,
    pub description: String,
    pub start_event_id: String,
    pub end_event_id: Option<String>,
    pub event_ids: Vec<String>,
    /// Number of tool and bash results.
    pub tool_count: usize,
    pub start_time: i64,
    pub end_time: Option<i64>,
    pub status: SessionStatus,
}

/// Sessions in chronological order. The invocation id separates concurrent
/// dispatches of one agent; streams without it fall back to the agent name.
pub fn derive_sub_agent_sessions<E: StreamEvent>(events: &[E]) -> Vec<SubAgentSession> {
    let mut sessions: Vec<SubAgentSession> = Vec::new();
    let mut open: IndexMap<(String, String), usize> = IndexMap::new();
    for event in events {
        let Some(agent) = event.subagent().filter(|agent| !agent.is_empty()) else {
            continue;
        };
        let key = (
            event.session_id().unwrap_or_default().to_owned(),
            agent.to_owned(),
        );
        if event.kind() == "subagent_start" {
            open.insert(key, sessions.len());
            sessions.push(started(event, agent));
            continue;
        }
        let Some(&index) = open.get(&key) else {
            continue;
        };
        let session = &mut sessions[index];
        session.event_ids.push(event.id().into());
        match event.kind() {
            "subagent_end" => {
                session.end_event_id = Some(event.id().into());
                session.end_time = Some(event.timestamp());
                session.status = if event.failed() {
                    SessionStatus::Error
                } else {
                    SessionStatus::Completed
                };
                open.shift_remove(&key);
            }
            "tool_result" | "bash_result" => session.tool_count += 1,
            _ => {}
        }
    }
    sessions
}

fn started<E: StreamEvent>(event: &E, agent: &str) -> SubAgentSession {
    let description = match event.content() {
        "" => format!("Starting {agent}"),
        content => content.into(),
    };
    SubAgentSession {
        id: event.id().into(),
        agent: agent.into(),
        description,
        start_event_id: event.id().into(),
        end_event_id: None,
        event_ids: vec![event.id().into()],
        tool_count: 0,
        start_time: event.timestamp(),
        end_time: None,
        status: SessionStatus::Running,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Ev {
        id: String,
        kind: &'static str,
        agent: &'static str,
        content: &'static str,
        session: Option<&'static str>,
        failed: bool,
        timestamp: i64,
    }

    impl StreamEvent for Ev {
        fn id(&self) -> &str {
            &self.id
        }
        fn kind(&self) -> &str {
            self.kind
        }
        fn content(&self) -> &str {
            self.content
        }
        fn subagent(&self) -> Option<&str> {
            Some(self.agent)
        }
        fn session_id(&self) -> Option<&str> {
            self.session
        }
        fn timestamp(&self) -> i64 {
            self.timestamp
        }
        fn failed(&self) -> bool {
            self.failed
        }
    }

    fn sessions(events: &[(&'static str, &'static str, bool)]) -> Vec<SubAgentSession> {
        tagged(
            &events
                .iter()
                .map(|(kind, agent, failed)| (*kind, *agent, None, *failed))
                .collect::<Vec<_>>(),
        )
    }

    fn tagged(
        events: &[(&'static str, &'static str, Option<&'static str>, bool)],
    ) -> Vec<SubAgentSession> {
        let events: Vec<Ev> = events
            .iter()
            .enumerate()
            .map(|(index, (kind, agent, session, failed))| Ev {
                id: format!("e{}", index + 1),
                kind,
                agent,
                content: if *kind == "subagent_start" && *agent == "recon" {
                    "scan target"
                } else {
                    ""
                },
                session: *session,
                failed: *failed,
                timestamp: index as i64 + 1,
            })
            .collect();
        derive_sub_agent_sessions(&events)
    }

    #[test]
    fn groups_a_start_end_pair_into_one_completed_session() {
        let found = sessions(&[
            ("subagent_start", "recon", false),
            ("subagent_end", "recon", false),
        ]);
        assert_eq!(found.len(), 1);
        assert_eq!(
            (found[0].agent.as_str(), found[0].description.as_str()),
            ("recon", "scan target")
        );
        assert_eq!(found[0].status, SessionStatus::Completed);
        assert_eq!(
            (found[0].end_event_id.as_deref(), found[0].end_time),
            (Some("e2"), Some(2))
        );
    }

    #[test]
    fn marks_failed_ends_as_errors() {
        let found = sessions(&[
            ("subagent_start", "exploit", false),
            ("subagent_end", "exploit", true),
        ]);
        assert_eq!(found[0].status, SessionStatus::Error);
    }

    #[test]
    fn leaves_a_session_running_until_its_end_arrives() {
        let found = sessions(&[
            ("subagent_start", "recon", false),
            ("tool_result", "recon", false),
        ]);
        assert_eq!(found[0].status, SessionStatus::Running);
        assert_eq!((&found[0].end_event_id, found[0].end_time), (&None, None));
    }

    #[test]
    fn counts_only_tool_and_bash_results() {
        let kinds = [
            "subagent_start",
            "tool_result",
            "bash_result",
            "ai_message",
            "subagent_end",
        ];
        let found = sessions(&kinds.map(|kind| (kind, "recon", false)));
        assert_eq!((found[0].tool_count, found[0].event_ids.len()), (2, 5));
    }

    #[test]
    fn ignores_an_end_with_no_matching_open_session() {
        assert!(sessions(&[("subagent_end", "ghost", false)]).is_empty());
    }

    #[test]
    fn derives_independent_sessions_for_interleaved_agents() {
        let found = sessions(&[
            ("subagent_start", "recon", false),
            ("subagent_start", "exploit", false),
            ("subagent_end", "exploit", true),
            ("subagent_end", "recon", false),
        ]);
        let states: Vec<_> = found
            .iter()
            .map(|session| (session.agent.as_str(), session.status))
            .collect();
        assert_eq!(
            states,
            [
                ("recon", SessionStatus::Completed),
                ("exploit", SessionStatus::Error)
            ]
        );
    }

    #[test]
    fn falls_back_to_a_default_description() {
        assert_eq!(
            sessions(&[("subagent_start", "exploit", false)])[0].description,
            "Starting exploit"
        );
    }

    #[test]
    fn invocation_ids_separate_parallel_dispatches_of_one_agent() {
        let found = tagged(&[
            ("subagent_start", "recon", Some("a"), false),
            ("subagent_start", "recon", Some("b"), false),
            ("tool_result", "recon", Some("a"), false),
            ("subagent_end", "recon", Some("a"), false),
        ]);
        assert_eq!((found[0].tool_count, found[1].tool_count), (1, 0));
        assert_eq!(found[1].status, SessionStatus::Running);
    }
}
