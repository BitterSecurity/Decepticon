//! Transition one objective after checking graph, evidence and workflow gates.

use std::collections::HashMap;

use quantum_agent_harness::agents::messages::tool_message;
use quantum_agent_harness::prelude::{BackendRef, CVal, Fail, ToolRef, tool_fn};
use quantum_agent_harness::quantum_agent::types::Command;
use quantum_agent_harness::quantum_agent_llm::tool::{ToolOutput, ToolRuntime};
use serde_json::{Map, Value, json};

use super::{
    Objective, ObjectiveOutcome, ObjectiveStatus, Opplan, commit::workflow_error, evidence,
    graph::inspect_plan, persist,
};

pub struct PreparedUpdate {
    pub plan: Opplan,
    pub fields: Vec<String>,
    pub evidence_check: Option<Vec<String>>,
}

fn status_label(status: ObjectiveStatus) -> &'static str {
    match status {
        ObjectiveStatus::Pending => "pending",
        ObjectiveStatus::InProgress => "in-progress",
        ObjectiveStatus::Completed => "completed",
        ObjectiveStatus::Blocked => "blocked",
        ObjectiveStatus::Cancelled => "cancelled",
    }
}

fn next_statuses(status: ObjectiveStatus) -> &'static str {
    match status {
        ObjectiveStatus::Pending => "cancelled, in-progress",
        ObjectiveStatus::InProgress => "blocked, cancelled, completed",
        ObjectiveStatus::Blocked => "cancelled, completed, in-progress",
        ObjectiveStatus::Completed | ObjectiveStatus::Cancelled => "",
    }
}

fn outcome_label(outcome: ObjectiveOutcome) -> &'static str {
    match outcome {
        ObjectiveOutcome::Finding => "finding",
        ObjectiveOutcome::NoFinding => "no-finding",
        ObjectiveOutcome::ObjectiveMet => "objective-met",
        ObjectiveOutcome::Inconclusive => "inconclusive",
        ObjectiveOutcome::InfrastructureError => "infrastructure-error",
        ObjectiveOutcome::ScopeRefused => "scope-refused",
        ObjectiveOutcome::Invalidated => "invalidated",
    }
}

fn transition_error(current: ObjectiveStatus, next: ObjectiveStatus) -> String {
    let current_label = status_label(current);
    let next_label = status_label(next);
    let head = format!("Invalid transition: {current_label} → {next_label}. ");
    let allowed = next_statuses(current);
    if !allowed.is_empty() {
        return format!("{head}Valid from '{current_label}': {allowed}");
    }
    match current {
        ObjectiveStatus::Completed => format!(
            "{head}'completed' is final. It reopens only when evidence it relied on is invalidated: revoke_plan_fact marks dependent objectives blocked for rework."
        ),
        ObjectiveStatus::Cancelled => format!(
            "{head}'cancelled' is final and cannot be rewritten. To do this work, add a new objective with commit_opplan."
        ),
        _ => head,
    }
}

fn optional_text<'a>(args: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str)
}

fn optional_refs(args: &Map<String, Value>) -> Option<Vec<String>> {
    args.get("evidence_refs")
        .and_then(Value::as_array)
        .map(|refs| {
            refs.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
}

fn unmet(objective: &Objective, plan: &Opplan) -> Vec<String> {
    let by_id: HashMap<_, _> = plan
        .objectives
        .iter()
        .map(|row| (row.id.as_str(), row))
        .collect();
    let facts: HashMap<_, _> = plan
        .facts
        .iter()
        .map(|fact| (fact.id.as_str(), fact))
        .collect();
    let mut missing = Vec::new();
    for id in &objective.blocked_by {
        if by_id
            .get(id.as_str())
            .is_none_or(|row| row.status != ObjectiveStatus::Completed)
        {
            missing.push(id.clone());
        }
    }
    for group in &objective.any_of {
        if !group.iter().any(|id| {
            by_id
                .get(id.as_str())
                .is_some_and(|row| row.status == ObjectiveStatus::Completed)
        }) {
            missing.push(format!("one of {}", group.join(", ")));
        }
    }
    for id in &objective.required_fact_ids {
        let verified = facts.get(id.as_str()).is_some_and(|fact| {
            fact.verified
                && !fact.evidence_refs.is_empty()
                && by_id
                    .get(fact.producer_id.as_str())
                    .is_some_and(|producer| producer.status == ObjectiveStatus::Completed)
        });
        if !verified {
            missing.push(format!("fact {id}"));
        }
    }
    missing
}

pub fn prepare(state: &Value, args: &Map<String, Value>) -> Result<PreparedUpdate, String> {
    let id = optional_text(args, "objective_id").unwrap_or("");
    let mut plan = persist::from_state(state)?;
    let index = plan
        .objectives
        .iter()
        .position(|row| row.id == id)
        .ok_or_else(|| {
            let available = plan
                .objectives
                .iter()
                .map(|row| row.id.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            format!("Objective '{id}' not found. Available: {available}")
        })?;
    let initial_inspection = inspect_plan(&plan.objectives, &plan.facts);
    if !initial_inspection.issues.is_empty() {
        return Err(format!(
            "Invalid OPPLAN graph: {}",
            initial_inspection
                .issues
                .iter()
                .map(|issue| issue.describe())
                .collect::<Vec<_>>()
                .join("; ")
        ));
    }
    let old = plan.objectives[index].clone();
    let status = optional_text(args, "status");
    let notes = optional_text(args, "notes");
    let owner = optional_text(args, "owner");
    let outcome = optional_text(args, "outcome");
    let refs = optional_refs(args);
    let versioned = plan.revision > 0;
    let effective_outcome = outcome
        .map(str::to_owned)
        .or_else(|| old.outcome.map(|value| outcome_label(value).to_owned()));
    let effective_notes = notes.unwrap_or(&old.notes);
    if versioned
        && (status == Some("blocked")
            || (status.is_none() && old.status == ObjectiveStatus::Blocked))
    {
        if !matches!(
            effective_outcome.as_deref(),
            Some("inconclusive" | "infrastructure-error" | "scope-refused" | "invalidated")
        ) {
            return Err("Blocked objectives require inconclusive, infrastructure-error, scope-refused, or invalidated outcome.".into());
        }
        if effective_notes.is_empty() {
            return Err("Blocked objectives require a reason in notes.".into());
        }
    }
    if versioned && matches!(status, Some("in-progress" | "completed")) {
        let missing = unmet(&old, &plan);
        if !missing.is_empty() {
            return Err(format!(
                "Objective {id} prerequisites are unmet: {}.",
                missing.join(", ")
            ));
        }
    }
    let effective_refs = refs.as_ref().unwrap_or(&old.evidence_refs).clone();
    if versioned
        && (status == Some("completed")
            || (status.is_none() && old.status == ObjectiveStatus::Completed))
    {
        if old.status == ObjectiveStatus::Blocked {
            return Err("Retry the blocked objective before completion.".into());
        }
        if effective_outcome.is_none() {
            return Err("Completed objectives require an explicit outcome.".into());
        }
        if effective_refs.is_empty() {
            return Err("Completed objectives require evidence references.".into());
        }
        if !matches!(
            effective_outcome.as_deref(),
            Some("finding" | "no-finding" | "objective-met")
        ) {
            return Err("Completion outcome must be finding, no-finding, or objective-met.".into());
        }
    }
    let mut updated = old.clone();
    let mut fields = Vec::new();
    if let Some(label) = status {
        let next: ObjectiveStatus = serde_json::from_value(json!(label)).map_err(|_| format!("Invalid status '{label}'. Valid: pending, in-progress, completed, blocked, cancelled"))?;
        if !old.status.can_transition_to(next) {
            return Err(transition_error(old.status, next));
        }
        if next == ObjectiveStatus::Completed {
            let unresolved = plan
                .objectives
                .iter()
                .filter(|row| row.parent_id.as_deref() == Some(id) && !row.status.resolved())
                .map(|row| row.id.as_str())
                .collect::<Vec<_>>();
            if !unresolved.is_empty() {
                return Err(format!(
                    "Cannot complete {id}: children still open: {}. Complete or cancel each child first.",
                    unresolved.join(", ")
                ));
            }
        }
        updated.status = next;
        fields.push(format!("status → {label}"));
    }
    if let Some(value) = notes {
        updated.notes = value.into();
        fields.push("notes".into());
    }
    if let Some(value) = outcome {
        updated.outcome = Some(
            serde_json::from_value::<ObjectiveOutcome>(json!(value))
                .map_err(|error| format!("Invalid outcome: {error}"))?,
        );
        fields.push("outcome".into());
    }
    if let Some(value) = refs {
        updated.evidence_refs = value;
        fields.push("evidence_refs".into());
    }
    if let Some(value) = owner {
        updated.owner = value.into();
        fields.push("owner".into());
    }
    plan.objectives[index] = updated;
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
    let evidence_check = (versioned
        && plan.objectives[index].status == ObjectiveStatus::Completed
        && !fields.is_empty())
    .then_some(effective_refs);
    if versioned && !fields.is_empty() {
        plan.revision += 1;
    }
    Ok(PreparedUpdate {
        plan,
        fields,
        evidence_check,
    })
}

fn error_output(message: String, id: &str) -> ToolOutput {
    ToolOutput::Message(tool_message(json!(message), id, None, "error"))
}

fn emit_phase_telemetry(state: &Value, objective: &Objective) {
    let sink = crate::event_log::telemetry::get_sink();
    if !sink.enabled() {
        return;
    }
    let phase = serde_json::to_value(objective.phase)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_default();
    let status = status_label(objective.status);
    let session = crate::event_log::telemetry::session_for_state(state);
    sink.record_phase(&phase, status, None, Some(&session));
}

pub fn tool(backend: BackendRef) -> ToolRef {
    tool_fn(
        "update_objective",
        "Update a single objective after get_objective. Validate status transitions, prerequisites and evidence. Call OPPLAN tools sequentially.",
        json!({
            "type":"object",
            "properties":{
                "objective_id":{"type":"string"},
                "status":{"anyOf":[{"type":"string"},{"type":"null"}]},
                "notes":{"anyOf":[{"type":"string"},{"type":"null"}]},
                "owner":{"anyOf":[{"type":"string"},{"type":"null"}]},
                "outcome":{"anyOf":[{"type":"string"},{"type":"null"}]},
                "evidence_refs":{"anyOf":[{"type":"array","items":{"type":"string"}},{"type":"null"}]}
            },
            "required":["objective_id"]
        }),
        move |args, runtime| {
            let backend = backend.clone();
            async move { update(&backend, args, runtime).await }
        },
    ).into_ref()
}

async fn update(
    backend: &BackendRef,
    args: Map<String, Value>,
    runtime: ToolRuntime,
) -> Result<ToolOutput, Fail> {
    let id = args
        .get("objective_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let prepared = match prepare(&runtime.state, &args) {
        Ok(prepared) => prepared,
        Err(error) => return Ok(error_output(error, &runtime.tool_call_id)),
    };
    if let Some(refs) = &prepared.evidence_check
        && let Some(error) = evidence::error(backend, &runtime, refs).await
    {
        return Ok(error_output(error, &runtime.tool_call_id));
    }
    match workflow_error(backend, &runtime, &prepared.plan).await {
        Ok(Some(error)) | Err(error) => return Ok(error_output(error, &runtime.tool_call_id)),
        Ok(None) => {}
    }
    if prepared.fields.is_empty() {
        return Ok(ToolOutput::Message(tool_message(
            json!(format!("No changes specified for {id}.")),
            &runtime.tool_call_id,
            None,
            "success",
        )));
    }
    let old_revision = runtime
        .state
        .get("plan_revision")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let pending = match persist::save(
        backend,
        &runtime.state,
        runtime.store(),
        runtime.ctx.context().cloned(),
        &prepared.plan,
        old_revision,
    )
    .await
    {
        Ok(pending) => pending,
        Err(_) if old_revision == 0 => None,
        Err(error) => {
            return Ok(error_output(
                format!("OPPLAN update was not saved: {error}"),
                &runtime.tool_call_id,
            ));
        }
    };
    if args.get("status").and_then(Value::as_str).is_some()
        && let Some(objective) = prepared.plan.objectives.iter().find(|row| row.id == id)
    {
        emit_phase_telemetry(&runtime.state, objective);
    }
    let completed = prepared
        .plan
        .objectives
        .iter()
        .filter(|row| row.status == ObjectiveStatus::Completed)
        .count();
    let content = format!(
        "Updated {id}: {}. Progress: {completed}/{} completed.",
        prepared.fields.join(", "),
        prepared.plan.objectives.len()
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
            "messages".into(),
            CVal::json(json!([tool_message(
                json!(content),
                &runtime.tool_call_id,
                None,
                "success"
            )])),
        ),
    ];
    if old_revision > 0 {
        updates.push((
            "plan_revision".into(),
            CVal::json(json!(prepared.plan.revision)),
        ));
    }
    if let Some(files) = pending {
        updates.push(("files".into(), CVal::json(files)));
    }
    Ok(ToolOutput::Command(Command::new(updates, Vec::new())))
}

#[cfg(test)]
mod tests;
