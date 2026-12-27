//! One reattachment to an interrupted run; never creates a new run.

use futures::StreamExt;

use super::{EventStream, StreamPart};
use crate::error::Error;

pub struct RecoverOptions {
    pub can_reconnect: Box<dyn Fn() -> bool>,
    pub reconnect: Box<dyn Fn(String) -> EventStream>,
    pub on_reconnect: Box<dyn Fn()>,
    pub on_recovered: Box<dyn Fn()>,
}

struct State {
    stream: EventStream,
    options: RecoverOptions,
    cursor: Option<String>,
    phase: Phase,
}

#[derive(PartialEq)]
enum Phase {
    Initial,
    Reattached,
    Recovered,
    Finished,
}

/// Follow `initial`, then reattach once from its last event id when it ends or
/// breaks while the run is still expected to produce events.
pub fn recover_stream(initial: EventStream, options: RecoverOptions) -> EventStream {
    let state = State {
        stream: initial,
        options,
        cursor: None,
        phase: Phase::Initial,
    };
    futures::stream::unfold(state, |mut state| async move {
        let item = state.next().await?;
        Some((item, state))
    })
    .boxed_local()
}

impl State {
    async fn next(&mut self) -> Option<Result<StreamPart, Error>> {
        if self.phase == Phase::Finished {
            return None;
        }
        if self.phase == Phase::Initial {
            match self.stream.next().await {
                Some(Ok(part)) => {
                    if let Some(id) = part.id.as_ref().filter(|id| !id.is_empty()) {
                        self.cursor = Some(id.clone());
                    }
                    return Some(Ok(part));
                }
                Some(Err(error)) if !recoverable(&error) => return self.fail(error),
                ended => {
                    let Some(cursor) = self
                        .cursor
                        .take()
                        .filter(|_| (self.options.can_reconnect)())
                    else {
                        return match ended {
                            Some(Err(error)) => self.fail(error),
                            _ => None,
                        };
                    };
                    (self.options.on_reconnect)();
                    self.stream = (self.options.reconnect)(cursor);
                    self.phase = Phase::Reattached;
                }
            }
        }
        let item = self.stream.next().await?;
        match &item {
            Err(_) => self.phase = Phase::Finished,
            Ok(_) if self.phase == Phase::Reattached => {
                self.phase = Phase::Recovered;
                (self.options.on_recovered)();
            }
            Ok(_) => {}
        }
        Some(item)
    }

    fn fail(&mut self, error: Error) -> Option<Result<StreamPart, Error>> {
        self.phase = Phase::Finished;
        Some(Err(error))
    }
}

fn recoverable(error: &Error) -> bool {
    error.name == "TypeError"
        || error.name == "MaxReconnectAttemptsError"
        || error
            .code
            .is_some_and(|code| ["ECONNRESET", "ETIMEDOUT", "ECONNREFUSED"].contains(&code))
}
