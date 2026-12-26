//! The conversation with the server: run lifecycle, queue and sessions.
//!
//! All tasks run on one thread. State is borrowed only between awaits, so every
//! step is atomic, as in the original's event loop.

mod checks;
mod complete;
mod config;
mod control;
mod events;
mod question;
mod restore;
mod run;
mod state;
mod stream;
mod switch;

pub use checks::{Checks, LiveChecks};
pub use state::{AgentState, BudgetUsage, PendingTool, RunState, StreamStats};
pub use switch::Commit;

use std::cell::{Ref, RefCell};
use std::rc::Rc;

use crate::api::GraphApi;
use crate::host::Host;
use crate::js;
use crate::types::{AgentEvent, EventKind};

pub struct Agent {
    host: Rc<Host>,
    client: Rc<dyn GraphApi>,
    checks: Rc<dyn Checks>,
    /// Reopen the latest session, and later sessions per mode.
    resume_thread: bool,
    env_thread_id: Option<String>,
    state: RefCell<AgentState>,
}

impl Agent {
    /// An agent for the configured server.
    pub fn live(host: Rc<Host>) -> Rc<Self> {
        let api_url = host.env.api_url();
        let client = Rc::new(host.client(&api_url));
        let checks = Rc::new(LiveChecks::new(host.clone(), api_url));
        let resume = host.env.get("DECEPTICON_RESUME_LATEST").as_deref() == Some("true");
        Self::new(host, client, checks, resume)
    }

    pub fn new(
        host: Rc<Host>,
        client: Rc<dyn GraphApi>,
        checks: Rc<dyn Checks>,
        resume_thread: bool,
    ) -> Rc<Self> {
        let env_thread_id = host.env.non_empty("DECEPTICON_THREAD_ID");
        let restoring = env_thread_id.is_some() || resume_thread;
        let assistant = host
            .env
            .non_empty("DECEPTICON_ASSISTANT_ID")
            .unwrap_or_else(|| "decepticon".into());
        let state = AgentState::new(assistant, host.runtime_workspace(), restoring);
        Rc::new(Self {
            host,
            client,
            checks,
            resume_thread,
            env_thread_id,
            state: RefCell::new(state),
        })
    }

    pub fn view(&self) -> Ref<'_, AgentState> {
        self.state.borrow()
    }

    /// Change state and wake the renderer.
    fn update<R>(&self, change: impl FnOnce(&mut AgentState) -> R) -> R {
        let result = change(&mut self.state.borrow_mut());
        self.host.redraw.notify_one();
        result
    }

    /// Detach locally; the server keeps the run.
    pub fn dispose(&self) {
        let stream = self.update(|state| {
            state.disposed = true;
            state.abort.clone()
        });
        if let Some(stream) = stream {
            stream.abort();
        }
    }

    fn add_event(&self, mut event: AgentEvent) {
        event.id = self.host.next_event_id();
        event.timestamp = js::now_ms();
        self.update(|state| state.push_event(event));
    }

    pub fn add_system_event(&self, content: &str) {
        self.add_event(AgentEvent::new(EventKind::System, content));
    }

    pub fn enqueue(&self, message: &str) {
        self.update(|state| state.queued.push(message.into()));
        self.add_system_event(&format!("Queued: \"{message}\""));
    }

    pub fn clear_queued_message(&self) {
        self.update(AgentState::clear_queue);
    }

    pub fn remove_queued_message(&self, index: usize) {
        self.update(|state| {
            if index < state.queued.len() {
                state.queued.remove(index);
            }
        });
    }

    pub fn edit_queued_message(&self, index: usize, message: &str) {
        if js::trim(message).is_empty() {
            return;
        }
        self.update(|state| {
            if let Some(queued) = state.queued.get_mut(index) {
                *queued = message.into();
            }
        });
    }

    /// Dismiss the error banner.
    pub fn clear_error(&self) {
        self.update(|state| state.error = None);
    }

    /// Start a fresh conversation when nothing is running or waiting.
    pub fn clear_events(&self) {
        let (controlled, busy) = {
            let state = self.view();
            let busy = state.abort.is_some()
                || state.run_state != RunState::Idle
                || state.active_question.is_some()
                || !state.queued.is_empty();
            (state.is_controlled() || state.restoring, busy)
        };
        if controlled {
            return;
        }
        if busy {
            self.add_system_event(
                "Finish or cancel the current run and handle /queue before starting a fresh conversation.",
            );
            return;
        }
        let workspace = self.host.runtime_workspace();
        self.update(|state| state.start_fresh(workspace));
    }
}
