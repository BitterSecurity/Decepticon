//! End of a stream, and delivery of the next waiting message.

use std::rc::Rc;
use std::time::Duration;

use super::Agent;
use crate::signal::AbortController;

impl Agent {
    pub(super) fn handle_stream_complete(
        self: &Rc<Self>,
        run: &AbortController,
        drain_queue: bool,
    ) {
        if run.is_aborted() {
            return;
        }
        let next = self.update(|state| {
            if let Some(ready) = state.ready_on_end.take() {
                ready.open();
            }
            if state.is_cancelling(run) {
                return None;
            }
            state.streaming_text.clear();
            // The stream can end before the server confirms a pause. Keep the
            // run identity until that request settles.
            if state.interrupting.is_some() || state.switching {
                state.deferred_completion = Some(run.clone());
                return None;
            }
            state.abort = None;
            // A pending question keeps the run paused behind its picker.
            if state.active_question.is_some() {
                return None;
            }
            state.run_id = None;
            state.reset_stream();
            let waiting = state
                .queued
                .first()
                .is_some_and(|message| !message.is_empty());
            if !waiting || !drain_queue || state.is_controlled() {
                return None;
            }
            let message = state.queued.remove(0);
            Some((
                message,
                state.selected_assistant.clone(),
                state.queue_generation,
            ))
        });
        if let Some((message, assistant, generation)) = next {
            let agent = self.clone();
            tokio::task::spawn_local(async move {
                tokio::time::sleep(Duration::from_millis(1)).await;
                agent.deliver_queued(message, &assistant, generation);
            });
        }
    }

    /// Submit a message taken from the queue, or put it back where it belongs
    /// if the mode changed or a control operation started meanwhile.
    fn deliver_queued(self: &Rc<Self>, message: String, assistant: &str, generation: u64) {
        let deliverable = {
            let state = self.view();
            if state.queue_generation != generation {
                return;
            }
            state.selected_assistant == assistant && !state.is_controlled()
        };
        if deliverable {
            self.submit(&message);
            return;
        }
        self.update(|state| match state.mode_sessions.get_mut(assistant) {
            Some(saved) => saved.queued.insert(0, message),
            None => state.queued.insert(0, message),
        });
    }

    pub(super) fn flush_deferred_completion(self: &Rc<Self>) {
        if let Some(run) = self.update(|state| state.deferred_completion.take()) {
            self.handle_stream_complete(&run, false);
        }
    }
}
