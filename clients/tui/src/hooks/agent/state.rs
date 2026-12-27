//! Everything the agent hook remembers between events.

use std::collections::{HashMap, HashSet};

use crate::signal::AbortController;
use crate::types::{ActiveQuestion, AgentEvent, Args};
use crate::utils::run_controls::RuntimeStatus;

pub(super) const RESTORE_ERROR: &str = "Session restore failed: ";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RunState {
    #[default]
    Idle,
    Connecting,
    Streaming,
    Paused,
}

impl RunState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Connecting => "connecting",
            Self::Streaming => "streaming",
            Self::Paused => "paused",
        }
    }

    /// Whether a run is being prepared or read.
    pub fn is_active(self) -> bool {
        matches!(self, Self::Connecting | Self::Streaming)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct PendingTool {
    pub name: String,
    pub args: Args,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct StreamStats {
    pub start_time: i64,
    pub total_tokens: f64,
    pub prompt_tokens: f64,
    pub completion_tokens: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BudgetUsage {
    pub spent: f64,
    pub cap: f64,
    pub pct: f64,
}

/// A one-way latch: opened once the run ID is known, or never will be.
#[derive(Clone, Default)]
pub(super) struct Ready(AbortController);

impl Ready {
    pub fn open(&self) {
        self.0.abort();
    }

    pub async fn wait(&self) {
        self.0.signal().aborted().await;
    }
}

/// A conversation set aside while another mode is active.
#[derive(Clone)]
pub(super) struct ModeSession {
    pub thread_id: Option<String>,
    pub workspace: String,
    pub events: Vec<AgentEvent>,
    pub last_count: usize,
    pub run_state: RunState,
    pub run_id: Option<String>,
    pub question: Option<ActiveQuestion>,
    pub asked: HashSet<String>,
    pub queued: Vec<String>,
}

#[derive(Default)]
pub struct AgentState {
    pub thread_id: Option<String>,
    pub events: Vec<AgentEvent>,
    /// Changes whenever `events` does.
    pub events_revision: u64,
    pub run_state: RunState,
    pub pending_tool: Option<PendingTool>,
    pub streaming_text: String,
    pub stream_stats: Option<StreamStats>,
    pub active_agent: Option<String>,
    pub runtime_status: Option<RuntimeStatus>,
    pub budget_usage: Option<BudgetUsage>,
    /// Assistant shown while no sub-agent is streaming.
    pub assistant_id: String,
    pub error: Option<String>,
    pub queued: Vec<String>,
    pub active_question: Option<ActiveQuestion>,
    pub restoring: bool,

    pub(super) disposed: bool,
    pub(super) last_count: usize,
    pub(super) abort: Option<AbortController>,
    pub(super) run_id: Option<String>,
    pub(super) switching: bool,
    pub(super) interrupting: Option<AbortController>,
    /// A hard cancel in progress and the stream it is stopping.
    pub(super) cancelling: Option<Option<AbortController>>,
    pub(super) queue_generation: u64,
    pub(super) ready: Option<Ready>,
    /// The latch to open when the stream ends without a run ID.
    pub(super) ready_on_end: Option<Ready>,
    pub(super) deferred_completion: Option<AbortController>,
    /// Question ids already shown; the tool body replays on resume.
    pub(super) asked: HashSet<String>,
    /// Mode selected with `/mode` or `/agent`.
    pub(super) selected_assistant: String,
    /// Assistant that owns the current thread.
    pub(super) thread_assistant: String,
    pub(super) workspace: String,
    pub(super) mode_sessions: HashMap<String, ModeSession>,
    pub(super) blue_restore_blocked: bool,
}

impl AgentState {
    pub(super) fn new(assistant: String, workspace: String, restoring: bool) -> Self {
        Self {
            assistant_id: assistant.clone(),
            selected_assistant: assistant.clone(),
            thread_assistant: assistant,
            workspace,
            restoring,
            ..Self::default()
        }
    }

    pub fn is_streaming(&self) -> bool {
        self.run_state.is_active()
    }

    /// A switch, pause or cancel is in progress.
    pub(super) fn is_controlled(&self) -> bool {
        self.switching || self.interrupting.is_some() || self.cancelling.is_some()
    }

    pub(super) fn is_cancelling(&self, stream: &AbortController) -> bool {
        matches!(&self.cancelling, Some(Some(current)) if current.same(stream))
    }

    pub(super) fn push_event(&mut self, event: AgentEvent) {
        self.events.push(event);
        self.events_revision += 1;
    }

    pub(super) fn set_events(&mut self, events: Vec<AgentEvent>) {
        self.events = events;
        self.events_revision += 1;
    }

    pub(super) fn reset_stream(&mut self) {
        self.run_state = RunState::Idle;
        self.pending_tool = None;
        self.streaming_text.clear();
        self.stream_stats = None;
        self.active_agent = None;
    }

    pub(super) fn clear_queue(&mut self) {
        self.queue_generation += 1;
        self.queued.clear();
    }

    pub(super) fn select(&mut self, assistant: &str) {
        self.selected_assistant = assistant.into();
        self.thread_assistant = assistant.into();
        self.assistant_id = assistant.into();
    }

    pub(super) fn clear_blue_restore_block(&mut self) {
        if std::mem::take(&mut self.blue_restore_blocked)
            && self
                .error
                .as_ref()
                .is_some_and(|error| error.starts_with(RESTORE_ERROR))
        {
            self.error = None;
        }
    }

    pub(super) fn start_fresh(&mut self, workspace: String) {
        self.set_events(Vec::new());
        self.thread_id = None;
        self.blue_restore_blocked = false;
        self.workspace = workspace;
        self.last_count = 0;
        self.run_id = None;
        self.queued.clear();
        self.active_question = None;
        self.asked.clear();
        self.run_state = RunState::Idle;
    }
}
