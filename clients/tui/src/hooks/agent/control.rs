//! Pause at a checkpoint and hard cancel.

use std::future::Future;
use std::rc::Rc;
use std::time::Duration;

use tokio::time::Instant;

use super::state::Ready;
use super::{Agent, RunState};
use crate::error::{Error, Result};
use crate::signal::{AbortController, AbortSignal};

/// Limit for one control operation, including the wait for the run ID.
const LIMIT: Duration = Duration::from_secs(10);

/// Run a request until the deadline or an abort, which also aborts the request.
async fn control_request<T, F: Future<Output = Result<T>>>(
    request: impl FnOnce(AbortSignal) -> F,
    deadline: Instant,
    timeout_message: &str,
    signal: &AbortSignal,
) -> Result<T> {
    signal.check()?;
    let controller = AbortController::default();
    let reason = tokio::select! {
        biased;
        result = request(controller.signal()) => return result,
        reason = signal.aborted() => reason,
        () = tokio::time::sleep_until(deadline) => Error::named("TimeoutError", timeout_message),
    };
    controller.abort_with(reason.clone());
    Err(reason)
}

async fn wait_for_run_id(
    ready: &Ready,
    deadline: Instant,
    message: &str,
    signal: &AbortSignal,
) -> Result<()> {
    let wait = |_| async {
        ready.wait().await;
        Ok(())
    };
    control_request(wait, deadline, message, signal).await
}

impl Agent {
    /// Interrupt the active run on the server, then detach from it. Returns the
    /// state to show afterwards.
    pub(super) async fn pause_run(&self, signal: &AbortSignal) -> Result<RunState> {
        let deadline = Instant::now() + LIMIT;
        let (stream, ready) = {
            let state = self.view();
            (state.abort.clone(), state.ready.clone())
        };
        if let (Some(_), Some(ready)) = (&stream, &ready) {
            let message = "Timed out waiting for the run ID; retry pausing or switching mode.";
            wait_for_run_id(ready, deadline, message, signal).await?;
        }
        signal.check()?;
        let (thread, run, active) = {
            let state = self.view();
            (
                state.thread_id.clone(),
                state.run_id.clone(),
                state.abort.is_some(),
            )
        };
        if active && ready.is_some() {
            let (Some(thread), Some(run)) = (&thread, &run) else {
                return Err(Error::new(
                    "No run ID was received; server pause could not be confirmed.",
                ));
            };
            let cancel = |signal| {
                self.client
                    .cancel_run(thread, run, true, "interrupt", signal)
            };
            let message = "Server pause did not acknowledge within 10 seconds.";
            control_request(cancel, deadline, message, signal).await?;
        }
        signal.check()?;
        if let Some(stream) = stream {
            stream.abort();
        }
        Ok(self.update(|state| {
            state.abort = None;
            state.ready = None;
            match (active, run.is_some() || state.run_state == RunState::Paused) {
                (true, true) => RunState::Paused,
                (true, false) => RunState::Idle,
                (false, _) => state.run_state,
            }
        }))
    }

    /// Pause the run at its checkpoint; the conversation can be resumed.
    pub fn interrupt(self: &Rc<Self>) {
        if self.view().is_controlled() {
            return;
        }
        let operation = AbortController::default();
        self.update(|state| state.interrupting = Some(operation.clone()));
        let agent = self.clone();
        tokio::task::spawn_local(async move {
            let signal = operation.signal();
            let paused = agent.pause_run(&signal).await;
            if !operation.is_aborted() {
                agent.show_paused(paused);
            }
            agent.update(|state| state.interrupting = None);
            agent.flush_deferred_completion();
        });
    }

    fn show_paused(&self, paused: Result<RunState>) {
        match paused {
            Ok(paused) => {
                self.update(|state| {
                    state.reset_stream();
                    state.run_state = paused;
                });
                self.add_system_event(if paused == RunState::Paused {
                    "Paused. Type /resume to continue, or send a new message."
                } else {
                    "No active run to pause."
                });
            }
            Err(error) => self.report(format!("Could not pause: {}", error.message)),
        }
    }

    /// Show a failure as the banner and in the conversation.
    pub(super) fn report(&self, message: String) {
        self.add_system_event(&message);
        self.update(|state| state.error = Some(message));
    }

    /// Stop the run and roll it back. This may supersede a pause, never a mode
    /// switch.
    pub fn cancel(self: &Rc<Self>) {
        let (stream, ready, thread, known_run) = {
            let state = self.view();
            if state.switching || state.cancelling.is_some() {
                return;
            }
            let ready = state.abort.as_ref().and(state.ready.clone());
            (
                state.abort.clone(),
                ready,
                state.thread_id.clone(),
                state.run_id.clone(),
            )
        };
        let interrupting = self.update(|state| {
            state.cancelling = Some(stream.clone());
            state.clear_queue();
            state.active_question = None;
            state.reset_stream();
            state.error = None;
            state.interrupting.clone()
        });
        if let Some(interrupting) = interrupting {
            interrupting.abort();
        }
        // Without a run ID, keep the stream just long enough to learn it.
        if let Some(stream) = stream
            .as_ref()
            .filter(|_| known_run.is_some() || ready.is_none())
        {
            stream.abort();
        }
        if known_run.is_none() && ready.is_none() {
            self.update(|state| {
                state.abort = None;
                state.cancelling = None;
            });
            self.add_system_event("Stopped before a run was dispatched.");
            return;
        }
        self.add_system_event("Cancelling run…");
        let agent = self.clone();
        tokio::task::spawn_local(async move {
            let cancelled = agent
                .cancel_on_server(stream.as_ref(), ready, thread, known_run)
                .await;
            agent.finish_cancel(stream.as_ref(), cancelled);
        });
    }

    async fn cancel_on_server(
        &self,
        stream: Option<&AbortController>,
        ready: Option<Ready>,
        thread: Option<String>,
        known_run: Option<String>,
    ) -> Result<()> {
        let deadline = Instant::now() + LIMIT;
        let signal = AbortSignal::default();
        if let (None, Some(ready)) = (&known_run, &ready) {
            wait_for_run_id(
                ready,
                deadline,
                "Timed out waiting for the run ID.",
                &signal,
            )
            .await?;
        }
        let run = known_run.or_else(|| self.view().run_id.clone());
        if let Some(stream) = stream {
            stream.abort();
        }
        let (Some(thread), Some(run)) = (thread, run) else {
            return Err(Error::new("No run ID was received."));
        };
        let cancel = |signal| {
            self.client
                .cancel_run(&thread, &run, true, "rollback", signal)
        };
        let message = "Server cancellation did not acknowledge within 10 seconds.";
        control_request(cancel, deadline, message, &signal)
            .await
            .map(drop)
    }

    fn finish_cancel(&self, stream: Option<&AbortController>, cancelled: Result<()>) {
        match cancelled {
            Ok(()) => self.add_system_event("Cancelled."),
            Err(error) => {
                if let Some(stream) = stream {
                    stream.abort();
                }
                self.report(format!("Local stream stopped, but server cancellation could not be confirmed: {} The run may still be active.", error.message));
            }
        }
        self.update(|state| {
            state.abort = None;
            state.run_id = None;
            state.ready = None;
            state.ready_on_end = None;
            state.deferred_completion = None;
            state.cancelling = None;
        });
    }
}
