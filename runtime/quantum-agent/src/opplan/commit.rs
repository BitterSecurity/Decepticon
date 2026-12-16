//! Validate a complete versioned OPPLAN submission before any backend write.

use std::collections::{HashMap, HashSet};

use quantum_agent_harness::agents::messages::tool_message;
use quantum_agent_harness::backends::BackendCx;
use quantum_agent_harness::prelude::{BackendRef, CVal, Fail, ToolRef, tool_fn};
use quantum_agent_harness::quantum_agent::types::Command;
use quantum_agent_harness::quantum_agent_llm::tool::{ToolOutput, ToolRuntime};
use serde_json::json;
use serde_json::{Map, Value};

use super::{
    Objective, ObjectiveStatus, Opplan, PlanFact,
    assign::assign_ids,
    attack::canonicalize_rows,
    dispatch::invalid_document_assignment,
    graph::{PlanInspection, inspect_plan},
    persist,
};
use crate::workflow::{
    WorkflowSnapshot,
    opplan::{artifact_path, validate_plan},
};

pub struct PreparedCommit {
    pub plan: Opplan,
    pub issued: Vec<(usize, String)>,
    pub inspection: PlanInspection,
}

struct Submission {
    objectives: Vec<Objective>,
    facts: Vec<PlanFact>,
    issued: Vec<(usize, String)>,
}

fn old_objectives(state: &Value) -> Result<HashMap<String, Objective>, String> {
    state
        .get("objectives")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|row| {
            serde_json::from_value::<Objective>(row.clone())
                .map(|objective| (objective.id.clone(), objective))
                .map_err(|error| error.to_string())
        })
        .collect()
}

fn old_facts(state: &Value) -> Result<HashMap<String, PlanFact>, String> {
    state
        .get("plan_facts")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|row| {
            serde_json::from_value::<PlanFact>(row.clone())
                .map(|fact| (fact.id.clone(), fact))
                .map_err(|error| error.to_string())
        })
        .collect()
}

pub fn prepare(
    state: &Value,
    args: &Map<String, Value>,
    new_id: impl FnMut() -> String,
) -> Result<PreparedCommit, String> {
    let current_revision = state
        .get("plan_revision")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let expected_revision = args
        .get("expected_revision")
        .and_then(Value::as_u64)
        .ok_or("expected_revision must be a non-negative integer")?;
    if expected_revision != current_revision {
        return Err(format!(
            "Stale OPPLAN revision: expected {current_revision}, got {expected_revision}."
        ));
    }
    let payload = || -> Result<Submission, String> {
        let old = old_objectives(state)?;
        let submitted = args
            .get("objectives")
            .and_then(Value::as_array)
            .cloned()
            .ok_or("objectives must be an array")?;
        let facts = args
            .get("facts")
            .filter(|value| !value.is_null())
            .or_else(|| state.get("plan_facts"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let existing_ids = old.keys().cloned().collect::<HashSet<_>>();
        let assigned = assign_ids(submitted, facts, &existing_ids, new_id)?;
        let rows = canonicalize_rows(assigned.objectives, &old)?;
        let proposed = rows
            .into_iter()
            .map(serde_json::from_value::<Objective>)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| error.to_string())?;
        let facts = assigned
            .facts
            .into_iter()
            .map(serde_json::from_value::<PlanFact>)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| error.to_string())?;
        Ok(Submission {
            objectives: proposed,
            facts,
            issued: assigned.issued,
        })
    }();
    let Submission {
        objectives,
        facts,
        issued,
    } = payload.map_err(|error| format!("Invalid OPPLAN payload: {error}"))?;
    let inspection = inspect_plan(&objectives, &facts);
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
    if objectives.is_empty() {
        return Err("OPPLAN must contain at least one objective.".into());
    }
    for objective in &objectives {
        if !objective.assigned_document_uuids.is_empty()
            && let Some(reason) =
                invalid_document_assignment(state, &objective.assigned_document_uuids)
        {
            return Err(format!(
                "Invalid document assignment for {}: {reason}",
                objective.id
            ));
        }
    }
    let old = old_objectives(state).map_err(|error| format!("Invalid OPPLAN payload: {error}"))?;
    let new: HashMap<_, _> = objectives
        .iter()
        .map(|objective| (objective.id.as_str(), objective))
        .collect();
    for (id, previous) in &old {
        if let Some(current) = new.get(id.as_str())
            && current.status != previous.status
        {
            return Err(format!("Use update_objective to change status of {id}."));
        }
        if matches!(
            previous.status,
            ObjectiveStatus::InProgress | ObjectiveStatus::Completed | ObjectiveStatus::Cancelled
        ) && new.get(id.as_str()).copied() != Some(previous)
        {
            return Err(format!(
                "Cannot rewrite or remove active/terminal objective {id}."
            ));
        }
    }
    for objective in &objectives {
        if !old.contains_key(&objective.id) && objective.status != ObjectiveStatus::Pending {
            return Err(format!(
                "New objective {} must start pending.",
                objective.id
            ));
        }
    }
    let old_facts = old_facts(state).map_err(|error| format!("Invalid OPPLAN payload: {error}"))?;
    let new_facts: HashMap<_, _> = facts.iter().map(|fact| (fact.id.as_str(), fact)).collect();
    for (id, fact) in &old_facts {
        if fact.verified && new_facts.get(id.as_str()).copied() != Some(fact) {
            return Err(format!("Cannot rewrite verified fact {id}."));
        }
    }
    for fact in &facts {
        if fact.verified && !old_facts.get(&fact.id).is_some_and(|old| old.verified) {
            return Err(format!(
                "Use record_plan_fact to record evidence for {}.",
                fact.id
            ));
        }
    }
    let name = args
        .get("engagement_name")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .or_else(|| state.get("engagement_name").and_then(Value::as_str))
        .unwrap_or("")
        .to_owned();
    let profile = args
        .get("threat_profile")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .or_else(|| state.get("threat_profile").and_then(Value::as_str))
        .unwrap_or("")
        .to_owned();
    Ok(PreparedCommit {
        plan: Opplan {
            engagement_name: name,
            threat_profile: profile,
            objectives,
            revision: current_revision + 1,
            facts,
        },
        issued,
        inspection,
    })
}

fn error_output(message: String, id: &str) -> ToolOutput {
    ToolOutput::Message(tool_message(json!(message), id, None, "error"))
}

pub(crate) async fn workflow_error(
    backend: &BackendRef,
    runtime: &ToolRuntime,
    plan: &Opplan,
) -> Result<Option<String>, String> {
    let Some(pin) = runtime
        .state
        .get("workflow_snapshot")
        .and_then(Value::as_str)
    else {
        return Ok(None);
    };
    let snapshot: WorkflowSnapshot =
        serde_json::from_str(pin).map_err(|error| format!("Invalid workflow: {error}"))?;
    let document = snapshot
        .validate()
        .map_err(|error| format!("Invalid workflow: {error}"))?;
    if let Some(error) = validate_plan(&snapshot, &plan.objectives, |_| None, &plan.facts)
        .map_err(|error| format!("Invalid workflow: {error}"))?
    {
        return Ok(Some(error));
    }
    if !plan
        .objectives
        .iter()
        .any(|row| row.status.prerequisite_bound())
    {
        return Ok(None);
    }
    let mut cx = BackendCx::new(
        &runtime.state,
        runtime.store(),
        runtime.ctx.context().cloned(),
    );
    let mut checked = HashMap::<String, Option<String>>::new();
    for reference in document
        .metadata
        .stages
        .iter()
        .flat_map(|stage| &stage.required_artifacts)
    {
        let path = artifact_path(reference);
        if checked.contains_key(&path) {
            continue;
        }
        let error = if !path.starts_with("/workspace/") {
            Some(format!("Evidence path must be under /workspace: {path}"))
        } else {
            match backend.read(&mut cx, &path, 0, 1).await {
                Err(error) => Some(format!("Cannot read evidence {path}: {error}")),
                Ok(result) => result
                    .error
                    .map(|error| format!("Cannot read evidence {path}: {error}")),
            }
        };
        checked.insert(path, error);
    }
    validate_plan(
        &snapshot,
        &plan.objectives,
        |refs| {
            refs.iter()
                .find_map(|reference| checked.get(reference).cloned().flatten())
        },
        &plan.facts,
    )
    .map_err(|error| format!("Invalid workflow: {error}"))
}

fn issued_repr(issued: &[(usize, String)]) -> String {
    let entries = issued
        .iter()
        .map(|(index, id)| format!("{index}: '{id}'"))
        .collect::<Vec<_>>()
        .join(", ");
    format!("{{{entries}}}")
}

pub fn tool(backend: BackendRef) -> ToolRef {
    let schemas: Value =
        serde_json::from_str(include_str!("../../assets/opplan_tool_schemas.json"))
            .expect("recorded OPPLAN tool schemas");
    let mut objective_schema = schemas["objective"].clone();
    let properties = objective_schema["properties"]
        .as_object_mut()
        .expect("objective properties");
    properties.insert("attack_tactic_id".into(), json!({"type":"string","description":"Enterprise ATT&CK tactic ID; canonical names and descriptions are filled by the server."}));
    properties.insert("attack".into(), json!({"anyOf":[{"type":"object"},{"type":"null"}],"description":"Existing annotation; canonical metadata is rebuilt from the pinned catalog."}));
    let mut fact_schema = schemas["fact"].clone();
    fact_schema["properties"]["producer_id"] = json!({"anyOf":[{"type":"string"},{"type":"integer","minimum":0}],"description":"Producer objective ID or its zero-based position in this submission."});
    tool_fn(
        "commit_opplan",
        "Commit the complete versioned OPPLAN DAG. Omit IDs for new nodes; reference new nodes by zero-based position. Preserve active and terminal objectives. Call OPPLAN tools sequentially.",
        json!({
            "type":"object",
            "properties":{
                "objectives":{"type":"array","items":objective_schema},
                "expected_revision":{"type":"integer","minimum":0},
                "facts":{"type":"array","items":fact_schema},
                "engagement_name":{"type":"string"},
                "threat_profile":{"type":"string"}
            },
            "required":["objectives","expected_revision"]
        }),
        move |args, runtime| {
            let backend = backend.clone();
            async move { commit(&backend, args, runtime).await }
        },
    ).into_ref()
}

async fn commit(
    backend: &BackendRef,
    args: Map<String, Value>,
    runtime: ToolRuntime,
) -> Result<ToolOutput, Fail> {
    let prepared = match prepare(&runtime.state, &args, || uuid::Uuid::new_v4().to_string()) {
        Ok(prepared) => prepared,
        Err(error) => return Ok(error_output(error, &runtime.tool_call_id)),
    };
    match workflow_error(backend, &runtime, &prepared.plan).await {
        Ok(Some(error)) | Err(error) => return Ok(error_output(error, &runtime.tool_call_id)),
        Ok(None) => {}
    }
    let expected_revision = prepared.plan.revision - 1;
    let pending = match persist::save(
        backend,
        &runtime.state,
        runtime.store(),
        runtime.ctx.context().cloned(),
        &prepared.plan,
        expected_revision,
    )
    .await
    {
        Ok(pending) => pending,
        Err(error) => {
            return Ok(error_output(
                format!("OPPLAN was not committed: {error}"),
                &runtime.tool_call_id,
            ));
        }
    };
    let plan = prepared.plan;
    let ready = if prepared.inspection.status_ready_ids.is_empty() {
        "none".into()
    } else {
        prepared.inspection.status_ready_ids.join(", ")
    };
    let content = format!(
        "Committed OPPLAN revision {} with {} objectives. Issued IDs by submitted position: {}. Status-ready: {ready}. Recheck RoE and evidence before dispatch.",
        plan.revision,
        plan.objectives.len(),
        issued_repr(&prepared.issued)
    );
    let mut updates = vec![
        (
            "objectives".into(),
            CVal::json(
                serde_json::to_value(&plan.objectives)
                    .map_err(|error| Fail::Py("ValueError", error.to_string()))?,
            ),
        ),
        ("plan_revision".into(), CVal::json(json!(plan.revision))),
        (
            "plan_facts".into(),
            CVal::json(
                serde_json::to_value(&plan.facts)
                    .map_err(|error| Fail::Py("ValueError", error.to_string()))?,
            ),
        ),
        (
            "engagement_name".into(),
            CVal::json(json!(plan.engagement_name)),
        ),
        (
            "threat_profile".into(),
            CVal::json(json!(plan.threat_profile)),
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
