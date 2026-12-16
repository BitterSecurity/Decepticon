//! Admission for an OPPLAN-bound specialist task.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

use quantum_agent_harness::agents::messages::tool_message;
use quantum_agent_harness::prelude::{BackendRef, Fail, ToolRef, tool_fn};
use quantum_agent_harness::quantum_agent_llm::tool::{ToolOutput, ToolRuntime};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::artifact::{ArtifactKind, ArtifactRegistry};
use crate::workflow::{WorkflowSnapshot, opplan::validate_transition};

use super::{ObjectiveStatus, Opplan, evidence, graph, persist};

fn reject(runtime: &ToolRuntime, reason: impl AsRef<str>) -> ToolOutput {
    ToolOutput::Message(tool_message(
        json!(format!("OPPLAN dispatch rejected: {}", reason.as_ref())),
        &runtime.tool_call_id,
        None,
        "error",
    ))
}

/// Keep Harness's subgraph execution and streams, while replacing its public
/// task schema with the OPPLAN-bound contract used by the Python coordinator.
pub fn planned_task_tool(original: ToolRef, backend: BackendRef) -> ToolRef {
    assert_eq!(original.name(), "task", "expected Harness task tool");
    let description = format!(
        "{} Bind each dispatch to task_id and current plan_revision. Document writers use the selected OPPLAN objective's assigned_document_uuids; the OPPLAN graph is checked before the subagent runs.",
        original.description()
    );
    tool_fn(
        "task",
        &description,
        json!({
            "type":"object",
            "properties":{
                "description":{"type":"string","description":"Complete specialist handoff and expected output"},
                "subagent_type":{"type":"string","description":"Registered specialist type"},
                "task_id":{"type":"string","description":"Current OPPLAN leaf objective ID"},
                "plan_revision":{"type":"integer","minimum":0,"description":"Revision observed when selecting task_id"}
            },
            "required":["description","subagent_type","task_id","plan_revision"]
        }),
        move |mut args: Map<String, Value>, runtime: ToolRuntime| {
            let original = original.clone();
            let backend = backend.clone();
            async move {
                let Some(task_id) = args
                    .remove("task_id")
                    .and_then(|value| value.as_str().map(str::to_owned))
                    .filter(|value| !value.is_empty())
                else {
                    return Ok::<_, Fail>(reject(&runtime, "task_id is required"));
                };
                let Some(revision) = args.remove("plan_revision").and_then(|value| value.as_u64()) else {
                    return Ok(reject(&runtime, "plan_revision must be a non-negative integer"));
                };
                let Some(role) = args.get("subagent_type").and_then(Value::as_str).map(str::to_owned) else {
                    return Ok(reject(&runtime, "subagent_type is required"));
                };
                if args.contains_key("assigned_document_uuids") {
                    return Ok(reject(&runtime, "task cannot override objective document assignment"));
                }
                if runtime
                    .state
                    .get("objectives")
                    .and_then(Value::as_array)
                    .is_none_or(Vec::is_empty)
                {
                    return Ok(reject(&runtime, "OPPLAN required before task delegation"));
                }
                if runtime
                    .state
                    .get("plan_facts")
                    .is_some_and(|value| !value.is_null() && !value.is_array())
                {
                    return Ok(reject(&runtime, "invalid OPPLAN facts"));
                }
                let plan = match persist::from_state(&runtime.state) {
                    Ok(plan) => plan,
                    Err(error) => return Ok(reject(&runtime, format!("invalid OPPLAN record: {error}"))),
                };
                if let Err(reason) = validated_document_assignment(
                    &plan,
                    &task_id,
                    &role,
                    &runtime.state,
                ) {
                    return Ok(reject(&runtime, reason));
                }
                let workflow = match runtime.state.get("workflow_snapshot") {
                    Some(Value::String(pin)) => match serde_json::from_str::<WorkflowSnapshot>(pin) {
                        Ok(snapshot) => Some(snapshot),
                        Err(error) => return Ok(reject(&runtime, format!("invalid workflow snapshot: {error}"))),
                    },
                    Some(Value::Null) | None => None,
                    Some(_) => return Ok(reject(&runtime, "invalid workflow snapshot")),
                };
                let required = Mutex::new(Vec::<String>::new());
                let reason = validate_dispatch(
                    &plan,
                    &task_id,
                    revision,
                    &role,
                    workflow.as_ref(),
                    |paths| {
                        required.lock().expect("artifact paths lock").extend_from_slice(paths);
                        None
                    },
                );
                match reason {
                    Err(error) => return Ok(reject(&runtime, error)),
                    Ok(Some(reason)) => return Ok(reject(&runtime, reason)),
                    Ok(None) => {}
                }
                let paths = required.into_inner().expect("artifact paths lock");
                if !paths.is_empty()
                    && let Some(error) = evidence::error(&backend, &runtime, &paths).await
                {
                    return Ok(reject(&runtime, error));
                }
                original.invoke(args, runtime).await
            }
        },
    )
    .into_ref()
}

pub(crate) fn is_document_writer(role: &str) -> bool {
    matches!(
        role,
        "verifier"
            | "finding_verifier"
            | "validator"
            | "bugclaw_validator"
            | "report"
            | "finding_reporter"
            | "report_drafter"
    )
}

/// Recheck objective-bound document IDs when dispatching a writer. OPPLAN
/// admission already checks nonempty assignments against committed findings;
/// dispatch must also reject a stale or corrupted checkpoint.
pub(crate) fn validated_document_assignment(
    plan: &Opplan,
    task_id: &str,
    role: &str,
    state: &Value,
) -> Result<Vec<Uuid>, String> {
    if !is_document_writer(role) || state.get("search_state").is_none() {
        return Ok(Vec::new());
    }
    let objective = plan
        .objectives
        .iter()
        .find(|item| item.id == task_id)
        .ok_or_else(|| format!("unknown OPPLAN objective {task_id}"))?;
    invalid_document_assignment(state, &objective.assigned_document_uuids)
        .map_or_else(|| Ok(objective.assigned_document_uuids.clone()), Err)
}

pub(super) fn invalid_document_assignment(state: &Value, assigned: &[Uuid]) -> Option<String> {
    let registry = match state.get("artifact_registry") {
        None | Some(Value::Null) => ArtifactRegistry::default(),
        Some(Value::String(raw)) if raw.is_empty() => ArtifactRegistry::default(),
        Some(Value::String(raw)) => match serde_json::from_str::<ArtifactRegistry>(raw) {
            Ok(registry) if registry.validate().is_ok() => registry,
            _ => return Some("invalid artifact registry for document assignment".into()),
        },
        Some(_) => return Some("invalid artifact registry for document assignment".into()),
    };
    let has_findings = registry.artifacts.values().any(|artifact| {
        artifact.draft.kind == ArtifactKind::Finding && !artifact.revisions.is_empty()
    });
    if has_findings && assigned.is_empty() {
        return Some("document writer requires assigned_document_uuids".into());
    }
    let mut seen = HashSet::new();
    for id in assigned {
        if !seen.insert(id) {
            return Some("duplicate assigned document UUID".into());
        }
        let Some(artifact) = registry.artifacts.get(&id.to_string()) else {
            return Some(format!("unknown assigned document UUID: {id}"));
        };
        if artifact.draft.kind != ArtifactKind::Finding || artifact.revisions.is_empty() {
            return Some(format!(
                "assigned document is not a committed finding: {id}"
            ));
        }
    }
    None
}

fn status_name(status: ObjectiveStatus) -> &'static str {
    match status {
        ObjectiveStatus::Pending => "pending",
        ObjectiveStatus::InProgress => "in-progress",
        ObjectiveStatus::Completed => "completed",
        ObjectiveStatus::Blocked => "blocked",
        ObjectiveStatus::Cancelled => "cancelled",
    }
}

/// Return a rejection reason before dispatching a specialist. `plan` must be
/// decoded from trusted checkpoint state; raw input validation belongs at ingress.
pub fn validate_dispatch<F>(
    plan: &Opplan,
    task_id: &str,
    selected_revision: u64,
    subagent_type: &str,
    workflow: Option<&WorkflowSnapshot>,
    check_artifacts: F,
) -> Result<Option<String>, String>
where
    F: Fn(&[String]) -> Option<String>,
{
    if plan.objectives.is_empty() {
        return Ok(Some("OPPLAN required before task delegation".into()));
    }
    if selected_revision != plan.revision {
        return Ok(Some(format!(
            "stale OPPLAN revision: selected {selected_revision}, current {}",
            plan.revision
        )));
    }
    let inspection = graph::inspect_plan(&plan.objectives, &plan.facts);
    if !inspection.issues.is_empty() {
        return Ok(Some(format!(
            "invalid OPPLAN graph: {}",
            inspection
                .issues
                .iter()
                .map(graph::GraphIssue::describe)
                .collect::<Vec<_>>()
                .join("; ")
        )));
    }
    let by_id: HashMap<_, _> = plan
        .objectives
        .iter()
        .map(|row| (row.id.as_str(), row))
        .collect();
    let facts_by_id: HashMap<_, _> = plan
        .facts
        .iter()
        .map(|fact| (fact.id.as_str(), fact))
        .collect();
    let Some(target) = by_id.get(task_id) else {
        return Ok(Some(format!("unknown OPPLAN objective {task_id}")));
    };
    if plan
        .objectives
        .iter()
        .any(|row| row.parent_id.as_deref() == Some(task_id))
    {
        return Ok(Some(format!("objective {task_id} is not a leaf")));
    }
    if !target.status.actionable() {
        return Ok(Some(format!(
            "objective {task_id} is not executable ({})",
            status_name(target.status)
        )));
    }
    if !target.owner.is_empty() && target.owner != subagent_type {
        return Ok(Some(format!(
            "objective {task_id} is owned by {}, not {subagent_type}",
            target.owner
        )));
    }
    if target.status == ObjectiveStatus::Pending
        && !inspection.status_ready_ids.iter().any(|id| id == task_id)
    {
        return Ok(Some(format!(
            "objective {task_id} is waiting for prerequisites"
        )));
    }
    let unmet = graph::unmet_prerequisites(target, &by_id, &facts_by_id);
    if !unmet.is_empty() {
        return Ok(Some(format!(
            "objective {task_id} is waiting for: {}",
            unmet.join(", ")
        )));
    }
    if let Some(workflow) = workflow {
        return validate_transition(
            workflow,
            &plan.objectives,
            task_id,
            subagent_type,
            false,
            check_artifacts,
            &plan.facts,
        );
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::opplan::{Objective, PlanFact};
    use serde::Deserialize;

    #[test]
    fn document_assignment_round_trips_with_old_objectives_defaulting_empty() {
        let cases: Vec<Case> =
            serde_json::from_str(include_str!("../../fixtures/opplan_dispatch_cases.json"))
                .unwrap();
        let mut objective = cases[1].objectives[0].clone();
        assert!(objective.assigned_document_uuids.is_empty());
        let id = Uuid::new_v4();
        objective.assigned_document_uuids.push(id);
        let restored: Objective =
            serde_json::from_value(serde_json::to_value(objective).unwrap()).unwrap();
        assert_eq!(restored.assigned_document_uuids, [id]);
    }

    #[test]
    fn dispatch_uses_selected_checkpoint_objective_not_task_claim() {
        let cases: Vec<Case> =
            serde_json::from_str(include_str!("../../fixtures/opplan_dispatch_cases.json"))
                .unwrap();
        let mut first = cases[1].objectives[0].clone();
        let fixtures: Value =
            serde_json::from_str(include_str!("../../fixtures/artifact_registry_cases.json"))
                .unwrap();
        let registry = &fixtures["committed_registry"];
        let id = Uuid::parse_str(
            registry["artifacts"]
                .as_object()
                .unwrap()
                .keys()
                .next()
                .unwrap(),
        )
        .unwrap();
        first.assigned_document_uuids = vec![id];
        let mut other = first.clone();
        other.id = "OTHER-OBJECTIVE".into();
        other.assigned_document_uuids.clear();
        let plan = Opplan {
            engagement_name: "local".into(),
            threat_profile: String::new(),
            objectives: vec![first.clone(), other],
            revision: 2,
            facts: vec![],
        };
        let state = json!({"search_state":"active", "artifact_registry":registry.to_string()});
        let restored: Opplan = serde_json::from_value(serde_json::to_value(plan).unwrap()).unwrap();
        assert_eq!(
            validated_document_assignment(&restored, &first.id, "finding_verifier", &state)
                .unwrap(),
            [id]
        );
        assert!(
            validated_document_assignment(&restored, "OTHER-OBJECTIVE", "finding_verifier", &state)
                .is_err()
        );

        let mut duplicate = restored.clone();
        duplicate.objectives[0].assigned_document_uuids.push(id);
        assert!(
            validated_document_assignment(&duplicate, &first.id, "finding_verifier", &state)
                .is_err()
        );
        let created = json!({"search_state":"active", "artifact_registry":fixtures["created_registry"].to_string()});
        assert!(
            validated_document_assignment(&restored, &first.id, "finding_verifier", &created)
                .is_err()
        );
        let mut wrong_kind = registry.clone();
        let id_key = id.to_string();
        wrong_kind["artifacts"][id_key.as_str()]["draft"]["kind"] = json!("hypothesis");
        let wrong_kind_state =
            json!({"search_state":"active", "artifact_registry":wrong_kind.to_string()});
        assert!(
            validated_document_assignment(
                &restored,
                &first.id,
                "finding_verifier",
                &wrong_kind_state
            )
            .is_err()
        );
    }

    #[test]
    fn document_writer_requires_exact_committed_assignment() {
        assert!(is_document_writer("finding_verifier"));
        assert!(!is_document_writer("recon"));
        let cases: Value =
            serde_json::from_str(include_str!("../../fixtures/artifact_registry_cases.json"))
                .unwrap();
        let registry = &cases["committed_registry"];
        let id = Uuid::parse_str(
            registry["artifacts"]
                .as_object()
                .unwrap()
                .keys()
                .next()
                .unwrap(),
        )
        .unwrap();
        let state = json!({"artifact_registry":registry.to_string()});
        assert!(invalid_document_assignment(&state, &[id]).is_none());
        assert!(invalid_document_assignment(&state, &[]).is_some());
        assert!(invalid_document_assignment(&state, &[id, id]).is_some());
        assert!(invalid_document_assignment(&state, &[Uuid::nil()]).is_some());
    }

    #[derive(Deserialize)]
    struct Case {
        name: String,
        objectives: Vec<Objective>,
        facts: Vec<PlanFact>,
        revision: u64,
        selected: u64,
        task_id: String,
        role: String,
        workflow_source: Option<String>,
        expected: Option<String>,
    }

    #[test]
    fn python_recorded_dispatch_admission_matches() {
        let cases: Vec<Case> =
            serde_json::from_str(include_str!("../../fixtures/opplan_dispatch_cases.json"))
                .expect("Python-recorded dispatch cases");
        assert_eq!(cases.len(), 14);
        for case in cases {
            let plan = Opplan {
                engagement_name: "local".into(),
                threat_profile: String::new(),
                objectives: case.objectives,
                revision: case.revision,
                facts: case.facts,
            };
            let workflow = case
                .workflow_source
                .map(WorkflowSnapshot::from_source)
                .transpose()
                .unwrap();
            assert_eq!(
                validate_dispatch(
                    &plan,
                    &case.task_id,
                    case.selected,
                    &case.role,
                    workflow.as_ref(),
                    |_| None,
                )
                .unwrap(),
                case.expected,
                "{}",
                case.name
            );
        }
    }
}
