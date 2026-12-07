//! Run-scoped compaction threshold and progress over the reusable Harness summarizer.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use quantum_agent_harness::agents::{Fut, Middleware, ModelCall, ModelResult, Next};
use quantum_agent_harness::middleware::summarization::Size;
use quantum_agent_harness::prelude::{Fail, StateKey, SummarizationMiddleware, SummarizationStage};
use serde_json::{Value, json};

use super::read;
use crate::event_log::EventLogMiddleware;

pub struct RunSummarizationMiddleware {
    inner: SummarizationMiddleware,
    event_log: Option<Arc<EventLogMiddleware>>,
}

impl RunSummarizationMiddleware {
    pub fn new(inner: SummarizationMiddleware) -> Self {
        Self {
            inner,
            event_log: None,
        }
    }

    pub fn with_event_log(mut self, event_log: EventLogMiddleware) -> Self {
        self.event_log = Some(Arc::new(event_log));
        self
    }
}

impl Middleware for RunSummarizationMiddleware {
    fn name(&self) -> String {
        self.inner.name()
    }

    fn channels(&self) -> Vec<(String, StateKey)> {
        self.inner.channels()
    }

    fn private_keys(&self) -> Vec<String> {
        self.inner.private_keys()
    }

    fn has_wrap_model_call(&self) -> bool {
        true
    }

    fn wrap_model_call<'a>(
        &'a self,
        request: ModelCall,
        next: Next<'a>,
    ) -> Fut<'a, Result<ModelResult, Fail>> {
        Box::pin(async move {
            let original = request.clone();
            let controls = read(&request)?;
            let mut scoped = self.inner.clone();
            if let Some(tokens) = controls.get("autocompact").and_then(|value| value.as_i64()) {
                scoped.trigger = vec![vec![Size::Tokens(tokens)]];
                scoped.keep = Size::Tokens((tokens / 10).max(256));
            }
            let summary_failed = Arc::new(AtomicBool::new(false));
            let failure = summary_failed.clone();
            let event_log = self.event_log.clone();
            scoped.observer = Some(Arc::new(move |stage, call| match stage {
                SummarizationStage::CheckStarted => {
                    let detail = "checking compaction threshold";
                    call.ctx
                        .write(json!({"type": "compact.start", "detail": detail}));
                    if let Some(log) = &event_log {
                        log.append_sync(
                            &Value::Object((*call.state).clone()),
                            "compact.start",
                            json!({"detail": detail}),
                        );
                    }
                }
                SummarizationStage::MainGenerationStarted => {
                    let detail = "context check complete";
                    call.ctx
                        .write(json!({"type": "compact.end", "detail": detail}));
                    if let Some(log) = &event_log {
                        log.append_sync(
                            &Value::Object((*call.state).clone()),
                            "compact.end",
                            json!({"detail": detail}),
                        );
                    }
                }
                SummarizationStage::SummarizerFailed => {
                    failure.store(true, Ordering::SeqCst);
                }
            }));
            match scoped.wrap_model_call(request, next).await {
                Err(_) if summary_failed.load(Ordering::SeqCst) => {
                    let detail = "summarization middleware failed; context not compacted this turn";
                    original.ctx.write(json!({
                        "type": "summarization_skipped",
                        "detail": detail
                    }));
                    if let Some(log) = &self.event_log {
                        log.append_sync(
                            &Value::Object((*original.state).clone()),
                            "compact.summarization_skipped",
                            json!({"detail": detail}),
                        );
                    }
                    next.run(original).await
                }
                result => result,
            }
        })
    }
}

#[cfg(test)]
mod tests;
