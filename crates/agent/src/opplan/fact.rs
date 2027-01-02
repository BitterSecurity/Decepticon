//! Attach existence-checked evidence to a declared plan fact.

pub mod revoke;

use quantum_agent_harness::agents::messages::tool_message;
use quantum_agent_harness::prelude::{BackendRef, CVal, Fail, ToolRef, tool_fn};
use quantum_agent_harness::quantum_agent::types::Command;
use quantum_agent_harness::quantum_agent_llm::tool::{ToolOutput, ToolRuntime};
use serde_json::{Map, Value, json};

use super::{ObjectiveStatus, Opplan, evidence, graph::inspect_plan, persist};

pub fn prepare_record(
    state: &Value,
    fact_id: &str,
    evidence_refs: Vec<String>,
) -> Result<Opplan, String> {
    let mut plan = persist::from_state(state)?;
    if plan.revision == 0 {
        return Err("Create a versioned DAG before recording facts.".into());
    }
    let Some(index) = plan.facts.iter().position(|fact| fact.id == fact_id) else {
        return Err(format!("Fact {fact_id} is not declared in OPPLAN."));
    };
    let fact = &plan.facts[index];
    if fact.verified {
        return Err(format!("Fact {fact_id} already has evidence."));
    }
    let producer = plan
        .objectives
        .iter()
        .find(|row| row.id == fact.producer_id);
    if producer.is_none_or(|row| row.status != ObjectiveStatus::Completed) {
        return Err(format!(
            "Producer {} must complete first.",
            fact.producer_id
        ));
    }
    if evidence_refs.is_empty() {
        return Err("A fact requires at least one evidence path.".into());
    }
    plan.facts[index].evidence_refs = evidence_refs;
    plan.facts[index].verified = true;
    let inspection = inspect_plan(&plan.objectives, &plan.facts);
    if !inspection.issues.is_empty() {
        return Err(format!(
            "Invalid OPPLAN graph: {}",
            inspection
                .issues
                .iter()
                .map(|issue| issue.describe())
                .collect::<Vec<_>>()
                .join("; ")
        ));
    }
    plan.revision += 1;
    Ok(plan)
}

fn error_output(message: String, id: &str) -> ToolOutput {
    ToolOutput::Message(tool_message(json!(message), id, None, "error"))
}

pub fn record_tool(backend: BackendRef) -> ToolRef {
    tool_fn(
        "record_plan_fact",
        "Attach workspace evidence to a declared plan fact after its producer objective completes. This checks evidence existence, not its truth.",
        json!({
            "type":"object",
            "properties":{
                "fact_id":{"type":"string"},
                "evidence_refs":{"type":"array","items":{"type":"string"}}
            },
            "required":["fact_id","evidence_refs"]
        }),
        move |args, runtime| {
            let backend = backend.clone();
            async move { record(&backend, args, runtime).await }
        },
    )
    .into_ref()
}

async fn record(
    backend: &BackendRef,
    args: Map<String, Value>,
    runtime: ToolRuntime,
) -> Result<ToolOutput, Fail> {
    let fact_id = args.get("fact_id").and_then(Value::as_str).unwrap_or("");
    let refs = args
        .get("evidence_refs")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let plan = match prepare_record(&runtime.state, fact_id, refs.clone()) {
        Ok(plan) => plan,
        Err(error) => return Ok(error_output(error, &runtime.tool_call_id)),
    };
    if let Some(error) = evidence::error(backend, &runtime, &refs).await {
        return Ok(error_output(error, &runtime.tool_call_id));
    }
    let pending = match persist::save(
        backend,
        &runtime.state,
        runtime.store(),
        runtime.ctx.context().cloned(),
        &plan,
        plan.revision - 1,
    )
    .await
    {
        Ok(pending) => pending,
        Err(error) => {
            return Ok(error_output(
                format!("Fact was not saved: {error}"),
                &runtime.tool_call_id,
            ));
        }
    };
    let facts = serde_json::to_value(&plan.facts)
        .map_err(|error| Fail::Py("ValueError", error.to_string()))?;
    let mut updates = vec![
        ("plan_facts".into(), CVal::json(facts)),
        ("plan_revision".into(), CVal::json(json!(plan.revision))),
        (
            "messages".into(),
            CVal::json(json!([tool_message(
                json!(format!(
                    "Recorded evidence for {fact_id}. The artifact exists; review its contents before relying on its claim."
                )),
                &runtime.tool_call_id,
                None,
                "success"
            )])),
        ),
    ];
    if let Some(files) = pending {
        updates.push(("files".into(), CVal::json(files)));
    }
    Ok(ToolOutput::Command(Command::new(updates, Vec::new())))
}

#[cfg(test)]
mod tests;
