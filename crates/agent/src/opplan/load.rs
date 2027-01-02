//! Restore an OPPLAN from the trusted engagement workspace.

use quantum_agent_harness::agents::messages::tool_message;
use quantum_agent_harness::backends::BackendCx;
use quantum_agent_harness::prelude::{BackendRef, CVal, Fail, ToolRef, tool_fn};
use quantum_agent_harness::quantum_agent::types::Command;
use quantum_agent_harness::quantum_agent_llm::tool::{ToolOutput, ToolRuntime};
use serde_json::{Value, json};

use super::{Opplan, graph::inspect_plan, persist};
use crate::engagement::bound_engagement;

fn response(runtime: &ToolRuntime, message: String, status: &str) -> ToolOutput {
    ToolOutput::Message(tool_message(
        json!(message),
        &runtime.tool_call_id,
        None,
        status,
    ))
}

fn restored(
    runtime: &ToolRuntime,
    plan: &Opplan,
    files: Option<Value>,
) -> Result<ToolOutput, Fail> {
    let objectives = serde_json::to_value(&plan.objectives)
        .map_err(|error| Fail::Py("ValueError", error.to_string()))?;
    let facts = serde_json::to_value(&plan.facts)
        .map_err(|error| Fail::Py("ValueError", error.to_string()))?;
    let content = format!(
        "Loaded {} objectives from {}. Engagement: {} | Revision {}",
        plan.objectives.len(),
        persist::VIRTUAL_PATH,
        plan.engagement_name,
        plan.revision
    );
    let mut updates = vec![
        ("objectives".into(), CVal::json(objectives)),
        (
            "engagement_name".into(),
            CVal::json(json!(plan.engagement_name)),
        ),
        (
            "threat_profile".into(),
            CVal::json(json!(plan.threat_profile)),
        ),
        ("plan_revision".into(), CVal::json(json!(plan.revision))),
        ("plan_facts".into(), CVal::json(facts)),
        (
            "messages".into(),
            CVal::json(json!([tool_message(
                json!(content),
                &runtime.tool_call_id,
                None,
                "success"
            )])),
        ),
    ];
    if let Some(files) = files {
        updates.push(("files".into(), CVal::json(files)));
    }
    Ok(ToolOutput::Command(Command::new(updates, Vec::new())))
}

pub fn tool(backend: BackendRef) -> ToolRef {
    tool_fn(
        "load_opplan",
        "Load the saved OPPLAN from this run's trusted engagement workspace. Legacy unversioned plans are upgraded after graph validation.",
        json!({"type":"object","properties":{}}),
        move |_args, runtime| {
            let backend = backend.clone();
            async move { load(&backend, runtime).await }
        },
    )
    .into_ref()
}

async fn load(backend: &BackendRef, runtime: ToolRuntime) -> Result<ToolOutput, Fail> {
    // The Python tool accepts an agent-supplied workspace_path. The Rust
    // engagement backend is bound by the launcher, so a model cannot select
    // another run's plan while restoring state.
    if runtime
        .state
        .get("workspace_path")
        .and_then(Value::as_str)
        .is_none_or(str::is_empty)
    {
        return Ok(response(
            &runtime,
            "No engagement workspace backend is configured.".into(),
            "error",
        ));
    }
    let mut cx = BackendCx::new(
        &runtime.state,
        runtime.store(),
        runtime.ctx.context().cloned(),
    );
    let result = match backend
        .read(&mut cx, persist::VIRTUAL_PATH, 0, 1_000_000)
        .await
    {
        Ok(result) => result,
        Err(error) => {
            return Ok(response(
                &runtime,
                format!("Failed to load opplan.json: {error}"),
                "error",
            ));
        }
    };
    if let Some(error) = result.error {
        if persist::is_missing(&error) {
            return Ok(response(
                &runtime,
                format!(
                    "No opplan.json found at {}. Use commit_opplan to create a new OPPLAN DAG.",
                    persist::VIRTUAL_PATH
                ),
                "success",
            ));
        }
        return Ok(response(
            &runtime,
            format!("Failed to load opplan.json: {error}"),
            "error",
        ));
    }
    if result.base64
        || result
            .encoding
            .as_deref()
            .is_some_and(|encoding| encoding != "utf-8")
    {
        return Ok(response(
            &runtime,
            "Failed to load opplan.json: expected utf-8 text".into(),
            "error",
        ));
    }
    let content = match result.content {
        Some(content) => content,
        None => {
            return Ok(response(
                &runtime,
                "Failed to load opplan.json: backend returned no file data".into(),
                "error",
            ));
        }
    };
    let mut plan: Opplan = match serde_json::from_str(&content) {
        Ok(plan) => plan,
        Err(error) => {
            return Ok(response(
                &runtime,
                format!("Failed to load opplan.json: {error}"),
                "error",
            ));
        }
    };
    if let Some(bound) = bound_engagement() {
        plan.engagement_name = bound;
    }
    let inspection = inspect_plan(&plan.objectives, &plan.facts);
    if !inspection.issues.is_empty() {
        return Ok(response(
            &runtime,
            format!(
                "Invalid OPPLAN graph: {}",
                inspection
                    .issues
                    .iter()
                    .map(|issue| issue.describe())
                    .collect::<Vec<_>>()
                    .join("; ")
            ),
            "error",
        ));
    }
    let mut files = None;
    if plan.revision == 0 && !plan.objectives.is_empty() {
        plan.revision = 1;
        files = match persist::save(
            backend,
            &runtime.state,
            runtime.store(),
            runtime.ctx.context().cloned(),
            &plan,
            0,
        )
        .await
        {
            Ok(files) => files,
            Err(error) => {
                return Ok(response(
                    &runtime,
                    format!("Failed to load opplan.json: Legacy OPPLAN upgrade failed: {error}"),
                    "error",
                ));
            }
        };
    }
    restored(&runtime, &plan, files)
}

#[cfg(test)]
mod tests;
