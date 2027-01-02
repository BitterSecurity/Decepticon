//! Harness middleware for a server-selected, checkpoint-pinned WORKFLOW.

use std::sync::Arc;

use quantum_agent_harness::agents::{
    Fut, HookOut, Middleware, ModelCall, ModelResult, Next, append_to_system, content_blocks,
    system_message,
};
use quantum_agent_harness::prelude::{CVal, Channel, CompiledSubAgent, Fail, StateKey, ToolRef};
use quantum_agent_harness::quantum_agent::runtime::NodeCtx;
use serde_json::{Map, Value, json};

use super::{
    Purpose, WorkflowCatalog, WorkflowMetadata, WorkflowSelection, WorkflowSnapshot, legacy,
    resolve_workflow, selection as choice,
};

fn workflow_error(message: impl Into<String>) -> Fail {
    Fail::Py("ValueError", message.into())
}

pub(super) fn configurable(context: Option<&Value>) -> Option<&Map<String, Value>> {
    let object = context?.as_object()?;
    match object.get("configurable") {
        Some(config) => config.as_object(),
        None => Some(object),
    }
}

fn selected(config: Option<&Map<String, Value>>) -> Result<WorkflowSelection, Fail> {
    serde_json::from_value(Value::Object(config.cloned().unwrap_or_default()))
        .map_err(|error| workflow_error(format!("invalid workflow selection: {error}")))
}

fn selected_planning(config: Option<&Map<String, Value>>) -> Result<WorkflowSelection, Fail> {
    let field = |name: &str| -> Result<Option<String>, Fail> {
        match config.and_then(|values| values.get(name)) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(value)) => Ok(Some(value.clone())),
            _ => Err(workflow_error(format!(
                "invalid planning selection: {name}"
            ))),
        }
    };
    Ok(WorkflowSelection {
        workflow_id: field("planning_workflow_id")?,
        workflow_default_id: Some("planning".into()),
        workflow_version: field("planning_workflow_version")?,
        workflow_snapshot: field("planning_workflow_snapshot")?,
    })
}

pub(super) fn checkpoint_pin<'a>(
    state: &'a Map<String, Value>,
    key: &str,
) -> Result<Option<&'a str>, Fail> {
    match state.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(pin)) if pin.is_empty() => Ok(None),
        Some(Value::String(pin)) => Ok(Some(pin)),
        _ => Err(workflow_error("invalid workflow checkpoint pin")),
    }
}

fn pinned_contract(state: &Map<String, Value>, key: &str, role: &str) -> Result<String, Fail> {
    let pin = checkpoint_pin(state, key)?
        .ok_or_else(|| workflow_error("workflow checkpoint pin is missing"))?;
    let snapshot: WorkflowSnapshot = serde_json::from_str(pin)
        .map_err(|error| workflow_error(format!("invalid workflow snapshot: {error}")))?;
    let document = snapshot.validate().map_err(workflow_error)?;
    let purpose = if key == "planning_workflow_snapshot" {
        Purpose::Planning
    } else {
        Purpose::Execution
    };
    if document.metadata.purpose != purpose {
        return Err(workflow_error(format!(
            "{} is not a {} workflow",
            snapshot.id,
            if purpose == Purpose::Planning {
                "planning"
            } else {
                "execution"
            }
        )));
    }
    document.compile(role).map_err(workflow_error)
}

/// A server-selected execution or planning workflow lives in protected graph state.
pub struct WorkflowMiddleware {
    role: String,
    catalog: Arc<WorkflowCatalog>,
    purpose: Purpose,
    /// Workflows the orchestrator may choose; empty for every other role.
    choices: Vec<WorkflowMetadata>,
}

/// A subagent is invoked from the parent's protected state, so its private
/// workflow channels may be inherited through this internal graph copy.
/// The original graph keeps its public input schema unchanged.
pub fn inherit_protected_state(mut subagent: CompiledSubAgent) -> CompiledSubAgent {
    let mut graph = (*subagent.graph).clone();
    for key in ["workflow_snapshot", "workflow_unselected", "objectives"] {
        if graph.state_keys.iter().any(|candidate| candidate == key)
            && !graph.input_keys.iter().any(|candidate| candidate == key)
        {
            graph.input_keys.push(key.into());
        }
    }
    subagent.graph = Arc::new(graph);
    subagent
}

impl WorkflowMiddleware {
    pub fn bundled(role: impl Into<String>) -> Result<Self, String> {
        Ok(Self::new(role, WorkflowCatalog::bundled()?))
    }

    pub fn bundled_planning() -> Result<Self, String> {
        Ok(Self {
            role: "soundwave".into(),
            catalog: Arc::new(WorkflowCatalog::bundled()?),
            purpose: Purpose::Planning,
            choices: Vec::new(),
        })
    }

    pub fn new(role: impl Into<String>, catalog: WorkflowCatalog) -> Self {
        let role = role.into();
        let choices = if role == "decepticon" {
            catalog.execution_choices()
        } else {
            Vec::new()
        };
        Self {
            role,
            catalog: Arc::new(catalog),
            purpose: Purpose::Execution,
            choices,
        }
    }

    fn pin_key(&self) -> &'static str {
        match self.purpose {
            Purpose::Execution => "workflow_snapshot",
            Purpose::Planning => "planning_workflow_snapshot",
        }
    }
}

impl Middleware for WorkflowMiddleware {
    fn name(&self) -> String {
        match self.purpose {
            Purpose::Execution => "WorkflowMiddleware",
            Purpose::Planning => "PlanningWorkflowMiddleware",
        }
        .into()
    }

    fn tools(&self) -> Vec<ToolRef> {
        if self.choices.is_empty() {
            return Vec::new();
        }
        vec![choice::tool(self.catalog.clone(), &self.choices)]
    }

    fn channels(&self) -> Vec<(String, StateKey)> {
        let mut channels = vec![(
            self.pin_key().into(),
            Channel::BinOp {
                reducer: Arc::new(|current: &CVal, update: &CVal| {
                    let left = current.to_value();
                    let right = update.to_value();
                    if left.as_str().is_some_and(|value| !value.is_empty())
                        && right.as_str().is_some_and(|value| !value.is_empty())
                        && left != right
                    {
                        return Err(workflow_error("workflow checkpoint pin cannot be changed"));
                    }
                    Ok(if left.as_str().is_some_and(|value| !value.is_empty()) {
                        current.clone()
                    } else {
                        update.clone()
                    })
                }),
                init: None,
            }
            .into(),
        )];
        if self.purpose == Purpose::Execution {
            channels.push(("objectives".into(), Channel::LastValue.into()));
            channels.push((
                "workflow_unselected".into(),
                Channel::BinOp {
                    reducer: Arc::new(|current: &CVal, update: &CVal| {
                        Ok(CVal::json(json!(
                            current.to_value().as_bool() == Some(true)
                                || update.to_value().as_bool() == Some(true)
                        )))
                    }),
                    init: None,
                }
                .into(),
            ));
        }
        channels
    }

    fn omit_from_input(&self) -> Vec<String> {
        let mut keys = vec![self.pin_key().into()];
        if self.purpose == Purpose::Execution {
            keys.push("objectives".into());
            keys.push("workflow_unselected".into());
        }
        keys
    }

    fn has_before_agent(&self) -> bool {
        true
    }

    fn before_agent<'a>(
        &'a self,
        state: &'a Map<String, Value>,
        ctx: &'a NodeCtx,
    ) -> Fut<'a, Result<HookOut, Fail>> {
        Box::pin(async move {
            let config = configurable(ctx.context());
            let selection = if self.purpose == Purpose::Planning {
                selected_planning(config)?
            } else {
                selected(config)?
            };
            let checkpoint = checkpoint_pin(state, self.pin_key())?;
            let unselected =
                state.get("workflow_unselected").and_then(Value::as_bool) == Some(true);
            let mut snapshot =
                resolve_workflow(&self.catalog, &selection, checkpoint, self.purpose)
                    .map_err(workflow_error)?;
            if snapshot.is_none()
                && self.purpose == Purpose::Execution
                && !unselected
                && legacy::unbound_checkpoint(state)
            {
                let mut legacy_selection = selection.clone();
                legacy_selection.workflow_id = Some("red-team".into());
                snapshot =
                    resolve_workflow(&self.catalog, &legacy_selection, checkpoint, self.purpose)
                        .map_err(workflow_error)?;
            }
            let Some(mut snapshot) = snapshot else {
                let mut updates = vec![("workflow_unselected".into(), json!(true))];
                if self.role == "decepticon"
                    && let Some(search_updates) =
                        crate::search::runtime::session_update(state, config, None)?
                {
                    updates.extend(search_updates);
                }
                return Ok(Some(updates));
            };
            if self.purpose == Purpose::Execution
                && checkpoint.is_none()
                && unselected
                && let Some(conflict) =
                    choice::plan_conflict(&snapshot, state).map_err(workflow_error)?
            {
                return Err(workflow_error(format!(
                    "cannot select workflow {} for an existing OPPLAN that does not follow it ({conflict}); resume without a workflow or start a new conversation",
                    snapshot.id
                )));
            }
            if self.purpose == Purpose::Execution
                && checkpoint.is_none()
                && selection.workflow_snapshot.is_none()
                && !unselected
                && legacy::unbound_checkpoint(state)
            {
                if selection.workflow_version.is_some() {
                    return Err(workflow_error(
                        "explicit workflow version cannot upgrade a legacy checkpoint",
                    ));
                }
                snapshot = legacy::legacy_snapshot(&snapshot).map_err(workflow_error)?;
            }
            let pin = serde_json::to_string(&snapshot)
                .map_err(|error| workflow_error(error.to_string()))?;
            let mut updates = vec![(self.pin_key().into(), json!(pin))];
            if self.role == "decepticon"
                && self.purpose == Purpose::Execution
                && let Some(search_updates) =
                    crate::search::runtime::session_update(state, config, Some(&snapshot))?
            {
                updates.extend(search_updates);
            }
            Ok(Some(updates))
        })
    }

    fn has_wrap_model_call(&self) -> bool {
        true
    }

    fn wrap_model_call<'a>(
        &'a self,
        mut request: ModelCall,
        next: Next<'a>,
    ) -> Fut<'a, Result<ModelResult, Fail>> {
        Box::pin(async move {
            if !self.choices.is_empty() {
                if choice::open(&request.state)? {
                    request.system = Some(append_to_system(
                        request.system.as_ref(),
                        &choice::guidance(&self.choices),
                    ));
                } else {
                    request.tools.retain(|tool| tool.name() != choice::TOOL);
                }
            }
            if self.purpose == Purpose::Execution
                && checkpoint_pin(&request.state, self.pin_key())?.is_none()
            {
                return next.run(request).await;
            }
            let contract = pinned_contract(&request.state, self.pin_key(), &self.role)?;
            let mut blocks = content_blocks(request.system.as_ref());
            blocks.push(json!({"type":"text","text":contract}));
            request.system = Some(system_message(json!(blocks)));
            next.run(request).await
        })
    }
}

#[cfg(test)]
mod tests;
