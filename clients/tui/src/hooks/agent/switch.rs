//! Changing the active assistant while keeping each mode's conversation.

use std::rc::Rc;

use futures::future::LocalBoxFuture;

use super::restore::messages;
use super::state::ModeSession;
use super::{Agent, RunState};
use crate::error::{Error, Result};
use crate::signal::AbortSignal;
use crate::utils::session_question::restored_question;
use crate::utils::thread_store::{ThreadListOptions, list_threads, validate_thread};

/// Work that must succeed after the run is paused and before the switch.
pub type Commit = Box<dyn FnOnce() -> LocalBoxFuture<'static, Result<()>>>;

impl Agent {
    /// Switch modes, pausing an active run first. False when refused; the
    /// reason is shown in the conversation.
    pub async fn select_assistant(self: &Rc<Self>, next: &str, commit: Option<Commit>) -> bool {
        let (restoring, controlled, current) = {
            let state = self.view();
            (
                state.restoring,
                state.is_controlled(),
                state.selected_assistant.clone(),
            )
        };
        if restoring {
            self.add_system_event("Wait for session restoration before switching mode.");
            return false;
        }
        if controlled {
            self.add_system_event(
                "A mode switch or run control operation is already in progress. Retry after it finishes.",
            );
            return false;
        }
        if next == current && commit.is_none() && next != "decepticon_intake" {
            self.update(super::AgentState::clear_blue_restore_block);
            return true;
        }
        self.update(|state| state.switching = true);
        let result = self.switch(&current, next, commit).await;
        if let Err(error) = &result {
            self.report(format!("Could not switch mode: {}", error.message));
        }
        self.update(|state| state.switching = false);
        self.flush_deferred_completion();
        result.is_ok()
    }

    /// Change the workspace of the current mode with its run paused.
    pub async fn mutate_workspace(self: &Rc<Self>, commit: Commit) -> bool {
        let current = self.view().selected_assistant.clone();
        self.select_assistant(&current, Some(commit)).await
    }

    async fn switch(&self, current: &str, next: &str, commit: Option<Commit>) -> Result<()> {
        if next == "decepticon_intake" {
            self.assert_intake_registered().await?;
        }
        if next == current && commit.is_none() {
            self.update(super::AgentState::clear_blue_restore_block);
            return Ok(());
        }
        // Refuse before pausing anything: the server may not serve Blue.
        if next == "autobot" && next != current && !self.checks.graph_registered(next).await? {
            return Err(Error::named(
                "NotAllowedError",
                "Blue graph (autobot) is not registered on this server. Install the optional AutoBot package or connect to a server with Blue support.",
            ));
        }
        let paused = self.pause_run(&AbortSignal::default()).await?;
        self.update(|state| {
            state.reset_stream();
            state.run_state = paused;
        });
        if let Some(commit) = commit {
            commit().await?;
        }
        if next == current {
            return Ok(());
        }
        self.set_aside(current, paused);
        let saved = self.update(|state| state.mode_sessions.get(next).cloned());
        let session = match saved {
            Some(saved) => saved,
            None => self.latest_session(next).await?,
        };
        self.open_mode(next, session);
        Ok(())
    }

    fn set_aside(&self, mode: &str, run_state: RunState) {
        self.update(|state| {
            let session = ModeSession {
                thread_id: state.thread_id.clone(),
                workspace: state.workspace.clone(),
                events: state.events.clone(),
                last_count: state.last_count,
                run_state,
                run_id: state.run_id.clone(),
                question: state.active_question.clone(),
                asked: state.asked.clone(),
                queued: state.queued.clone(),
            };
            state.mode_sessions.insert(mode.into(), session);
        });
    }

    /// The mode's latest saved conversation when resuming, or an empty one.
    async fn latest_session(&self, mode: &str) -> Result<ModeSession> {
        let mut session = ModeSession {
            thread_id: None,
            workspace: self.host.runtime_workspace(),
            events: Vec::new(),
            last_count: 0,
            run_state: RunState::Idle,
            run_id: None,
            question: None,
            asked: Default::default(),
            queued: Vec::new(),
        };
        if !self.resume_thread {
            return Ok(session);
        }
        let options = ThreadListOptions {
            assistant_id: Some(mode.into()),
            limit: Some(1),
            ..Default::default()
        };
        let Some(previous) = list_threads(&self.host, options).await?.into_iter().next() else {
            return Ok(session);
        };
        let id = previous.thread_id;
        validate_thread(&self.host, &id, AbortSignal::default()).await?;
        let checkpoint = self.client.get_state(&id, AbortSignal::default()).await?;
        session.last_count = messages(&checkpoint).len();
        session.question = restored_question(&checkpoint);
        session.events = self.restored_events(&checkpoint);
        if session.question.is_some() {
            session.run_state = RunState::Paused;
        }
        session.workspace = previous.workspace_path.unwrap_or(session.workspace);
        session.thread_id = Some(id);
        Ok(session)
    }

    fn open_mode(&self, mode: &str, session: ModeSession) {
        self.update(|state| {
            state.thread_id = session.thread_id;
            state.workspace = session.workspace;
            state.last_count = session.last_count;
            state.set_events(session.events);
            state.run_id = session.run_id;
            state.active_question = session.question;
            state.asked = session.asked;
            state.queued = session.queued;
            state.reset_stream();
            state.run_state = session.run_state;
            state.error = None;
            state.select(mode);
            state.blue_restore_blocked = false;
        });
    }
}
