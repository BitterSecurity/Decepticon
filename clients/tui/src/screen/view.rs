//! Builds the frame for each layout.

use super::history::{History, Source};
use super::{Screen, View};
use crate::components::activity::Activity;
use crate::components::footer::FooterView;
use crate::components::messages::{self, error::error_message};
use crate::components::plan::opplan_status;
use crate::components::sessions::coordinator_panel;
use crate::components::transcript::{Pager, transcript_lines};
use crate::components::{Look, dim, plain, tinted};
use crate::hooks::agent::{AgentState, RunState};
use crate::hooks::blue_notifications::BlueStatus;
use crate::hooks::opplan::derive_opplan;
use crate::hooks::spinner::Spinner;
use crate::js;
use crate::streaming::derive_sub_agent_sessions;
use crate::types::{AgentEvent, EventKind, ScreenMode};
use crate::ui::{BoxNode, Frame, Node, Text, column, draw, row};
use crate::utils::markdown;
use crate::utils::theme::{FOCUS, GROUND, MUTED, RAISED};
use crate::viewport::{self, Viewport};

/// A frame and the finished lines to print above it.
pub struct Shown {
    pub frame: Frame,
    pub added: String,
    /// The conversation has a new height, so the next frame differs.
    pub unsettled: bool,
}

impl Screen {
    /// Draw the current state.
    pub fn draw(&mut self) -> Shown {
        let agent = self.actions.agent.clone();
        let agent = agent.view();
        let view = self.view();
        self.enter(view);
        let added = match view {
            View::Inline => self.finished(&agent),
            _ => String::new(),
        };
        self.printed = agent.events_revision;
        let level = self.appearance.level;
        let width = self.size.layout;
        let frame = draw(self.node(view, &agent), width, level);
        Shown {
            frame,
            added,
            unsettled: view == View::Fullscreen && self.viewport.measure(),
        }
    }

    /// Parts start over whenever their layout is shown again.
    fn enter(&mut self, view: View) {
        if self.drawn.replace(view) == Some(view) {
            return;
        }
        self.viewport = Viewport::new();
        self.pager = Pager::default();
        self.history = History::default();
        self.activity = Activity::default();
        self.spinner = Spinner::default();
        let state = self.actions.agent.view().run_state;
        self.sync_spinner(view, state);
    }

    pub(super) fn sync_spinner(&mut self, view: View, state: RunState) {
        let shown = matches!(view, View::Fullscreen | View::Inline);
        self.spinner.set_active(shown && state.is_active());
    }

    fn node(&mut self, view: View, agent: &AgentState) -> Node {
        match view {
            View::Restoring => dim("Restoring conversation…").into(),
            View::Fullscreen => self.fullscreen(agent).into(),
            View::InlineTranscript => row().child(self.inline_transcript(agent)).into(),
            View::Inline => row().child(self.inline(agent)).into(),
        }
    }

    fn look(&self) -> Look {
        Look {
            screen: self.mode,
            expanded: false,
            now: js::now_ms(),
            markdown: markdown::Options {
                columns: self.size.known.then_some(self.size.columns),
                ..self.appearance.markdown
            },
        }
    }

    fn conversation(&self, agent: &AgentState) -> String {
        format!("{}-{}", self.opened.get(), agent.assistant_id)
    }

    fn finished(&mut self, agent: &AgentState) -> String {
        let source = Source {
            conversation: self.conversation(agent),
            version: &self.actions.host.version(),
            events: &agent.events,
            sessions: &derive_sub_agent_sessions(&agent.events),
            look: self.look(),
            columns: self.size.layout,
            level: self.appearance.level,
        };
        self.history.print(&source)
    }

    pub(super) fn transcript(&self) -> Vec<String> {
        transcript_lines(&self.actions.agent.view().events, self.size.columns)
    }

    fn activity(&mut self, agent: &AgentState) -> BoxNode {
        Activity::node(
            &mut self.activity,
            agent.run_state,
            &agent.assistant_id,
            agent.stream_stats,
            self.spinner.tick(),
            js::now_ms(),
        )
    }

    fn error(&self, agent: &AgentState) -> Option<BoxNode> {
        let error = agent.error.as_deref().filter(|error| !error.is_empty())?;
        Some(error_message(error, true, &self.look()))
    }

    fn footer(&self, agent: &AgentState) -> BoxNode {
        let host = &self.actions.host;
        self.footer.node(&FooterView {
            assistant: &agent.assistant_id,
            active_agent: agent.active_agent.as_deref(),
            engagement: &host.env.text("DECEPTICON_ENGAGEMENT"),
            model: &host.model_override(),
            run_state: agent.run_state,
            runtime: agent.runtime_status.as_ref(),
            budget: agent.budget_usage,
        })
    }

    /// The prompt or what takes its place.
    fn controls(&self, view: View, agent: &AgentState) -> Option<BoxNode> {
        if let Some(picker) = &self.picker {
            return Some(picker.node(self.size.rows));
        }
        if let Some(question) = &self.question {
            let node = question.node(self.size.columns, self.size.rows);
            let hint = "Esc opens commands without discarding this question. /answer returns to the question.";
            return Some(match view {
                View::Inline => column().child(node).child(dim(hint)),
                _ => node,
            });
        }
        let waiting = agent.queued.first().map(String::as_str);
        let waiting = waiting.filter(|message| {
            agent.run_state.is_active() && view != View::InlineTranscript && !message.is_empty()
        });
        let (.., composer) = self.composer.as_ref()?;
        Some(composer.node(self.size.columns, waiting))
    }

    fn header(&self) -> BoxNode {
        let title = format!("Decepticon · {}", self.actions.host.version());
        let place = match self.mode {
            ScreenMode::Transcript => "Transcript · Esc back",
            ScreenMode::Prompt => "Conversation",
        };
        let rest = format!(" · {place} · /tui inline · /mouse off");
        row()
            .shrink(0)
            .padding_x(1)
            .background(RAISED)
            .child(tinted(title, FOCUS).bold())
            .child(tinted(rest, MUTED))
    }

    fn fullscreen(&mut self, agent: &AgentState) -> BoxNode {
        let look = self.look();
        let live = AgentEvent {
            id: "__streaming__".into(),
            timestamp: look.now,
            ..AgentEvent::new(EventKind::AiMessage, agent.streaming_text.clone())
        };
        let mut events = agent.events.clone();
        events.extend((!agent.streaming_text.is_empty()).then_some(live));
        let screen = viewport::Screen {
            look,
            level: self.appearance.level,
            columns: self.size.columns,
            expand_all: self.mode == ScreenMode::Transcript,
            session: &self.conversation(agent),
        };
        self.viewport.update(&events, &screen);
        let running = agent
            .pending_tool
            .as_ref()
            .map(|tool| tinted(format!("Running: {}", tool.name), MUTED).truncate());
        let below = column()
            .shrink(0)
            .child(self.activity(agent))
            .children(running)
            .children(self.error(agent))
            .children(self.controls(View::Fullscreen, agent))
            .child(self.footer(agent));
        column()
            .height(self.size.rows)
            .width(self.size.columns)
            .clip()
            .background(GROUND)
            .child(self.header())
            .child(self.viewport.node())
            .child(below)
    }

    fn inline_transcript(&self, agent: &AgentState) -> BoxNode {
        let lines = transcript_lines(&agent.events, self.size.columns);
        column()
            .grow(1)
            .child(self.pager.node(&lines, self.size.rows))
            .children(self.controls(View::InlineTranscript, agent))
            .children(self.error(agent))
            .child(self.footer(agent))
    }

    fn inline(&mut self, agent: &AgentState) -> BoxNode {
        let look = self.look();
        let sessions = derive_sub_agent_sessions(&agent.events);
        let panel = (!sessions.is_empty()).then(|| {
            let panel = coordinator_panel(&sessions, &agent.events, &look);
            row().margin_top(1).children(panel)
        });
        let live = agent.streaming_text.as_str();
        let live = (!live.is_empty()).then(|| messages::ai(live, true, &look));
        let plan = derive_opplan(&agent.events);
        let status = column()
            .margin_top(1)
            .children(self.blue_line(agent))
            .child(self.footer(agent))
            .children(queue_line(agent));
        column()
            .grow(1)
            .children(panel)
            .child(self.activity(agent))
            .children(agent.pending_tool.as_ref().map(messages::pending_tool))
            .children(live)
            .children(plan.as_ref().and_then(opplan_status))
            .children(self.error(agent))
            .children(self.controls(View::Inline, agent))
            .child(status)
    }

    fn blue_line(&self, agent: &AgentState) -> Option<Text> {
        let blue = self.blue.view();
        let known = matches!(
            blue.status,
            BlueStatus::Connected | BlueStatus::Disconnected
        );
        let shown = agent.assistant_id == "autobot" || known || blue.unread_count > 0;
        shown.then(|| {
            dim(format!(
                "Blue · {} · collector {} · AI {} · unread {} · /blue inbox",
                blue.status.as_str(),
                blue.collector_status,
                blue.ai_status,
                blue.unread_count
            ))
            .truncate()
        })
    }
}

fn queue_line(agent: &AgentState) -> Option<Text> {
    let waiting = agent.queued.len();
    (waiting > 0).then(|| plain(format!("{waiting} waiting · /queue to edit or remove")).dim())
}
