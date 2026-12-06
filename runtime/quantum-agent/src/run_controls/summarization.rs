//! Run-scoped compaction threshold over the reusable Harness summarizer.

use quantum_agent_harness::agents::{Fut, Middleware, ModelCall, ModelResult, Next};
use quantum_agent_harness::middleware::summarization::Size;
use quantum_agent_harness::prelude::{Fail, StateKey, SummarizationMiddleware};

use super::read;

pub struct RunSummarizationMiddleware {
    inner: SummarizationMiddleware,
}

impl RunSummarizationMiddleware {
    pub fn new(inner: SummarizationMiddleware) -> Self {
        Self { inner }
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
            let controls = read(&request)?;
            let mut scoped = self.inner.clone();
            if let Some(tokens) = controls.get("autocompact").and_then(|value| value.as_i64()) {
                scoped.trigger = vec![vec![Size::Tokens(tokens)]];
                scoped.keep = Size::Tokens((tokens / 10).max(256));
            }
            scoped.wrap_model_call(request, next).await
        })
    }
}

#[cfg(test)]
mod tests;
