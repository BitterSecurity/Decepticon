//! Revoke a verified fact and invalidate dependent objective work transitively.

use std::collections::{BTreeSet, HashMap};

use quantum_agent_harness::agents::messages::tool_message;
use quantum_agent_harness::prelude::{BackendRef, CVal, Fail, ToolRef, tool_fn};
use quantum_agent_harness::quantum_agent::types::Command;
use quantum_agent_harness::quantum_agent_llm::tool::{ToolOutput, ToolRuntime};
use serde_json::{Map, Value, json};

use super::super::{
    ObjectiveOutcome, ObjectiveStatus, Opplan,
    graph::{inspect_plan, unmet_prerequisites},
    persist,
};

pub struct PreparedRevocation {
    pub plan: Opplan,
    pub affected: BTreeSet<String>,
}

fn graph_error(plan: &Opplan) -> Option<String> {
    let inspection = inspect_plan(&plan.objectives, &plan.facts);
    (!inspection.issues.is_empty()).then(|| {
        format!(
            "Invalid OPPLAN graph: {}",
            inspection
                .issues
                .iter()
                .map(|issue| issue.describe())
                .collect::<Vec<_>>()
                .join("; ")
        )
    })
}

pub fn prepare_revoke(
    state: &Value,
    fact_id: &str,
    reason: &str,
) -> Result<PreparedRevocation, String> {
    let mut plan = persist::from_state(state)?;
    if plan.revision == 0 {
        return Err("Create a versioned DAG before revoking facts.".into());
    }
    let reason = reason.trim();
    if reason.is_empty() {
        return Err("A fact revocation requires a reason.".into());
    }
    if let Some(error) = graph_error(&plan) {
        return Err(error);
    }
    let Some(index) = plan
        .facts
        .iter()
        .position(|fact| fact.id == fact_id && fact.verified)
    else {
        return Err(format!("Fact {fact_id} is not verified in OPPLAN."));
    };
    plan.facts[index].verified = false;
    let mut affected = BTreeSet::new();
    loop {
        let mut changed = false;
        let snapshot = plan.objectives.clone();
        let by_id: HashMap<_, _> = snapshot
            .iter()
            .map(|objective| (objective.id.as_str(), objective))
            .collect();
        for fact in &mut plan.facts {
            if fact.verified
                && by_id[fact.producer_id.as_str()].status != ObjectiveStatus::Completed
            {
                fact.verified = false;
                changed = true;
            }
        }
        let facts_by_id: HashMap<_, _> = plan
            .facts
            .iter()
            .map(|fact| (fact.id.as_str(), fact))
            .collect();
        for objective in &mut plan.objectives {
            if !objective.status.prerequisite_bound() {
                continue;
            }
            let unmet = unmet_prerequisites(objective, &by_id, &facts_by_id);
            let incomplete_children = snapshot.iter().any(|child| {
                child.parent_id.as_deref() == Some(objective.id.as_str())
                    && !child.status.resolved()
            });
            if unmet.is_empty() && !incomplete_children {
                continue;
            }
            objective.status = ObjectiveStatus::Blocked;
            objective.outcome = Some(ObjectiveOutcome::Invalidated);
            objective.owner.clear();
            let note = format!("Invalidated by {fact_id}: {reason}");
            if objective.notes.is_empty() {
                objective.notes = note;
            } else {
                objective.notes.push('\n');
                objective.notes.push_str(&note);
            }
            affected.insert(objective.id.clone());
            changed = true;
        }
        if !changed {
            break;
        }
    }
    if let Some(error) = graph_error(&plan) {
        return Err(error);
    }
    plan.revision += 1;
    Ok(PreparedRevocation { plan, affected })
}

fn error_output(message: String, id: &str) -> ToolOutput {
    ToolOutput::Message(tool_message(json!(message), id, None, "error"))
}

pub fn tool(backend: BackendRef) -> ToolRef {
    tool_fn(
        "revoke_plan_fact",
        "Revoke a verified fact when evidence is invalidated. Block active and completed dependent objectives transitively while preserving their audit trail.",
        json!({
            "type":"object",
            "properties":{
                "fact_id":{"type":"string"},
                "reason":{"type":"string"}
            },
            "required":["fact_id","reason"]
        }),
        move |args, runtime| {
            let backend = backend.clone();
            async move { revoke(&backend, args, runtime).await }
        },
    )
    .into_ref()
}

async fn revoke(
    backend: &BackendRef,
    args: Map<String, Value>,
    runtime: ToolRuntime,
) -> Result<ToolOutput, Fail> {
    let fact_id = args.get("fact_id").and_then(Value::as_str).unwrap_or("");
    let reason = args.get("reason").and_then(Value::as_str).unwrap_or("");
    let prepared = match prepare_revoke(&runtime.state, fact_id, reason) {
        Ok(prepared) => prepared,
        Err(error) => return Ok(error_output(error, &runtime.tool_call_id)),
    };
    let previous_revision = prepared.plan.revision - 1;
    let pending = match persist::save(
        backend,
        &runtime.state,
        runtime.store(),
        runtime.ctx.context().cloned(),
        &prepared.plan,
        previous_revision,
    )
    .await
    {
        Ok(pending) => pending,
        Err(error) => {
            return Ok(error_output(
                format!("Fact revocation was not saved: {error}"),
                &runtime.tool_call_id,
            ));
        }
    };
    let affected = if prepared.affected.is_empty() {
        "none".into()
    } else {
        prepared
            .affected
            .iter()
            .cloned()
            .collect::<Vec<_>>()
            .join(", ")
    };
    let content = format!(
        "Revoked {fact_id}. Blocked dependent objectives: {affected}. Reassess the evidence before retry."
    );
    let mut updates = vec![
        (
            "objectives".into(),
            CVal::json(
                serde_json::to_value(&prepared.plan.objectives)
                    .map_err(|error| Fail::Py("ValueError", error.to_string()))?,
            ),
        ),
        (
            "plan_facts".into(),
            CVal::json(
                serde_json::to_value(&prepared.plan.facts)
                    .map_err(|error| Fail::Py("ValueError", error.to_string()))?,
            ),
        ),
        (
            "plan_revision".into(),
            CVal::json(json!(prepared.plan.revision)),
        ),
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
    if let Some(files) = pending {
        updates.push(("files".into(), CVal::json(files)));
    }
    Ok(ToolOutput::Command(Command::new(updates, Vec::new())))
}

#[cfg(test)]
mod tests;
