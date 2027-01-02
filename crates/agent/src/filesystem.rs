//! Decepticon's filesystem tool surface over the Harness middleware.
//!
//! The product's bash tool owns shell execution. Harness's generic filesystem
//! middleware also registers `execute` for executable backends and recursive
//! `delete`. The Python tool selection omits both, so remove them while
//! retaining its filesystem hooks, channels and tool wrapper.

use quantum_agent_harness::agents::{Middleware, ModelCall, ModelResult, Next};
use quantum_agent_harness::prelude::*;
use quantum_agent_harness::quantum_agent::prelude::StateKey;
use quantum_agent_harness::quantum_agent_llm::tool_node::ToolCallWrapper;

pub struct DecepticonFilesystemMiddleware {
    inner: FilesystemMiddleware,
}

impl DecepticonFilesystemMiddleware {
    pub fn new(backend: BackendRef) -> Self {
        Self {
            inner: FilesystemMiddleware::new(backend),
        }
    }
}

impl Middleware for DecepticonFilesystemMiddleware {
    fn name(&self) -> String {
        "DecepticonFilesystemMiddleware".into()
    }

    fn tools(&self) -> Vec<ToolRef> {
        self.inner
            .tools()
            .into_iter()
            .filter(|tool| !matches!(tool.name(), "execute" | "delete"))
            .collect()
    }

    fn channels(&self) -> Vec<(String, StateKey)> {
        self.inner.channels()
    }

    fn has_wrap_model_call(&self) -> bool {
        self.inner.has_wrap_model_call()
    }

    fn wrap_model_call<'a>(
        &'a self,
        req: ModelCall,
        next: Next<'a>,
    ) -> quantum_agent_harness::agents::Fut<'a, Result<ModelResult, Fail>> {
        self.inner.wrap_model_call(req, next)
    }

    fn tool_wrapper(&self) -> Option<ToolCallWrapper> {
        self.inner.tool_wrapper()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn executable_backend_exposes_scoped_filesystem_tool_surface() {
        let root = tempfile::tempdir().expect("workspace");
        let backend: BackendRef = Arc::new(LocalShellBackend::new(root.path(), true));
        assert!(backend.supports_execution());
        let middleware = DecepticonFilesystemMiddleware::new(backend);
        let names: Vec<_> = middleware
            .tools()
            .iter()
            .map(|tool| tool.name().to_string())
            .collect();
        assert!(names.iter().any(|name| name == "read_file"));
        assert!(names.iter().any(|name| name == "write_file"));
        assert!(!names.iter().any(|name| name == "execute"));
        assert!(!names.iter().any(|name| name == "delete"));
        assert!(middleware.has_wrap_model_call());
        assert!(middleware.tool_wrapper().is_some());
    }
}
