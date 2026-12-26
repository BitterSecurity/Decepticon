//! The graphs a server serves, keyed by graph id (`quantum-agent.json` `graphs`).

use std::sync::Arc;

use indexmap::IndexMap;
use quantum_agent::errors::Fail;
use quantum_agent::graph::Graph;

/// Per-run compile options a request can set (`interrupt_before` / `interrupt_after` of a run).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CompileOverrides {
    pub interrupt_before: Option<Vec<String>>,
    pub interrupt_after: Option<Vec<String>>,
}

impl CompileOverrides {
    pub fn is_empty(&self) -> bool {
        self.interrupt_before.is_none() && self.interrupt_after.is_none()
    }
}

/// Builds the graph again with run-specific compile options.
pub type GraphFactory = Arc<dyn Fn(&CompileOverrides) -> Result<Graph, Fail> + Send + Sync>;

/// A served graph: the compiled graph, and optionally how to rebuild it with per-run options.
#[derive(Clone)]
pub struct RegisteredGraph {
    pub graph: Arc<Graph>,
    factory: Option<GraphFactory>,
}

impl RegisteredGraph {
    /// The graph for a run with these overrides (the registered graph when there are none).
    pub fn for_run(&self, ov: &CompileOverrides) -> Result<Arc<Graph>, String> {
        if ov.is_empty() {
            return Ok(self.graph.clone());
        }
        match &self.factory {
            Some(f) => f(ov).map(Arc::new).map_err(|e| e.repr()),
            None => Err("this graph does not support run-level interrupt_before/interrupt_after".into()),
        }
    }
}

/// Graph id → graph, in registration order.
#[derive(Clone, Default)]
pub struct GraphRegistry {
    graphs: IndexMap<String, RegisteredGraph>,
    descriptions: std::collections::HashMap<String, String>,
}

impl GraphRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Serve a compiled graph under `graph_id`.
    pub fn register(&mut self, graph_id: &str, graph: Arc<Graph>) -> &mut Self {
        self.graphs.insert(graph_id.into(), RegisteredGraph { graph, factory: None });
        self
    }

    /// Serve a graph built by `factory` (called once now, and per run that overrides compile
    /// options such as `interrupt_before`).
    pub fn register_factory(&mut self, graph_id: &str, factory: GraphFactory) -> Result<&mut Self, Fail> {
        let graph = Arc::new(factory(&CompileOverrides::default())?);
        self.graphs.insert(graph_id.into(), RegisteredGraph { graph, factory: Some(factory) });
        Ok(self)
    }

    pub fn get(&self, graph_id: &str) -> Option<&RegisteredGraph> {
        self.graphs.get(graph_id)
    }

    /// The description of a graph (`quantum-agent.json` `{"path", "description"}`): its default
    /// assistant's `description`.
    pub fn set_description(&mut self, graph_id: &str, description: impl Into<String>) -> &mut Self {
        self.descriptions.insert(graph_id.into(), description.into());
        self
    }

    pub fn descriptions(&self) -> std::collections::HashMap<String, String> {
        self.descriptions.clone()
    }

    /// Graph ids in registration order.
    pub fn ids(&self) -> Vec<String> {
        self.graphs.keys().cloned().collect()
    }
}
