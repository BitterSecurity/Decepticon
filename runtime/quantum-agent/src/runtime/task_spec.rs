//! One dispatch of a sub-agent in a replay: the role, the task text, what it
//! covers, and the recording to replay.

use std::sync::Arc;

use futures::future::BoxFuture;
use quantum_agent_harness::prelude::Fail;
use serde_json::{Value, json};

use crate::python_object::{Py, or_default};

/// One dispatch handed to a [`Dispatcher`].
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SubAgentTaskSpec {
    /// The sub-agent role to run, for example `recon`.
    pub agent_name: String,
    pub prompt: String,
    /// The OPPLAN objectives this dispatch covers.
    pub objective_ids: Vec<String>,
    /// The ATT&CK techniques that led to the selection.
    pub technique_tags: Vec<String>,
    /// The recording to replay. Without one the dispatch runs live.
    pub replay_record_path: Option<String>,
    /// The dispatcher must only describe what it would do.
    pub dry_run: bool,
}

impl SubAgentTaskSpec {
    pub fn new(agent_name: impl Into<String>, prompt: impl Into<String>) -> Self {
        Self {
            agent_name: agent_name.into(),
            prompt: prompt.into(),
            ..Self::default()
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "agent_name": self.agent_name,
            "prompt": self.prompt,
            "objective_ids": self.objective_ids,
            "technique_tags": self.technique_tags,
            "replay_record_path": self.replay_record_path,
            "dry_run": self.dry_run,
        })
    }

    /// Reads what [`Self::to_json`] gives. Ids, tags and the path become text.
    pub fn from_json(value: &Value) -> Result<Self, Fail> {
        let value = Py::from(value);
        let agent_name = value.item("agent_name")?.text();
        let prompt = value.item("prompt")?.text();
        let texts = |key: &str| -> Result<Vec<String>, Fail> {
            let items = or_default(value.get(key)?, Py::List(Vec::new())).items()?;
            Ok(items.iter().map(Py::text).collect())
        };
        Ok(Self {
            agent_name,
            prompt,
            objective_ids: texts("objective_ids")?,
            technique_tags: texts("technique_tags")?,
            replay_record_path: value
                .get("replay_record_path")?
                .filter(|path| **path != Py::None)
                .map(Py::text),
            dry_run: value.get("dry_run")?.is_some_and(Py::truthy),
        })
    }
}

/// Runs one sub-agent for a spec and gives its result. The orchestrator
/// implements it.
pub type Dispatcher =
    Arc<dyn Fn(SubAgentTaskSpec) -> BoxFuture<'static, Result<Value, Fail>> + Send + Sync>;
