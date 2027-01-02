//! Admission for an OPPLAN-bound specialist task.

use std::collections::HashMap;
use std::sync::Mutex;

use quantum_agent_harness::agents::messages::tool_message;
use quantum_agent_harness::prelude::{BackendRef, CVal, Fail, ToolRef, tool_fn};
use quantum_agent_harness::quantum_agent_llm::tool::{ToolOutput, ToolRuntime};
use serde_json::{Map, Value, json};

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

fn specialist_text_is_empty(output: &ToolOutput) -> bool {
    let ToolOutput::Command(command) = output else {
        return false;
    };
    command.update.iter().any(|(key, value)| {
        if key != "messages" {
            return false;
        }
        value
            .to_value()
            .as_array()
            .and_then(|list| list.first())
            .and_then(|message| message["content"].as_str())
            .is_some_and(|text| text.trim().is_empty())
    })
}

/// Record the empty result so one later `before_model` writer can block the objective.
fn publish_failure_receipt(
    mut output: ToolOutput,
    call_id: &str,
    task_id: &str,
    subagent_type: &str,
) -> ToolOutput {
    let ToolOutput::Command(command) = &mut output else {
        return output;
    };
    command.update.push((
        "delegation_failure_events".into(),
        CVal::json(json!({
            call_id: {"task_id": task_id, "subagent_type": subagent_type}
        })),
    ));
    output
}

/// Harness reports `success` even when a specialist returned no text, which the
/// coordinator then reads as finished work and delegates again.
fn flag_empty_result(mut output: ToolOutput, task_id: &str) -> ToolOutput {
    let ToolOutput::Command(command) = &mut output else {
        return output;
    };
    for (key, value) in &mut command.update {
        if key != "messages" {
            continue;
        }
        let mut messages = value.to_value();
        let Some(message) = messages.as_array_mut().and_then(|list| list.first_mut()) else {
            continue;
        };
        if message["content"]
            .as_str()
            .is_some_and(|text| text.trim().is_empty())
        {
            message["content"] = json!(format!(
                "Specialist returned no result for objective {task_id}. Do not dispatch it again \
                 unchanged: record it as blocked (infrastructure-error) and report the failure."
            ));
            message["status"] = json!("error");
            *value = CVal::json(messages);
        }
    }
    output
}

/// Keep Harness's subgraph execution and streams, while replacing its public
/// task schema with the OPPLAN-bound contract used by the Python coordinator.
pub fn planned_task_tool(original: ToolRef, backend: BackendRef) -> ToolRef {
    assert_eq!(original.name(), "task", "expected Harness task tool");
    let description = format!(
        "{} Bind each dispatch to task_id and current plan_revision; the OPPLAN graph is checked before the subagent runs.",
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
                let Some(role) = args.get("subagent_type").and_then(Value::as_str) else {
                    return Ok(reject(&runtime, "subagent_type is required"));
                };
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
                    role,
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
                let call_id = runtime.tool_call_id.clone();
                let role = role.to_owned();
                let output = original.invoke(args, runtime).await?;
                let empty = specialist_text_is_empty(&output);
                let output = flag_empty_result(output, &task_id);
                Ok(if empty {
                    publish_failure_receipt(output, &call_id, &task_id, &role)
                } else {
                    output
                })
            }
        },
    )
    .into_ref()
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

    fn task_output(content: &str) -> ToolOutput {
        ToolOutput::Command(quantum_agent_harness::quantum_agent::types::Command::new(
            vec![(
                "messages".into(),
                CVal::json(json!([tool_message(
                    json!(content),
                    "call-1",
                    None,
                    "success"
                )])),
            )],
            Vec::new(),
        ))
    }

    fn task_message(output: ToolOutput) -> Value {
        let ToolOutput::Command(command) = output else {
            panic!("expected a command");
        };
        command.update[0].1.to_value()[0].clone()
    }

    fn receipt(output: &ToolOutput) -> Option<Value> {
        let ToolOutput::Command(command) = output else {
            panic!("expected a command");
        };
        command
            .update
            .iter()
            .find(|(key, _)| key == "delegation_failure_events")
            .map(|(_, value)| value.to_value())
    }

    #[test]
    fn empty_specialist_result_is_an_error() {
        let output = task_output(" \n");
        assert!(specialist_text_is_empty(&output));
        let flagged = flag_empty_result(output, "OBJ-1");
        let published = publish_failure_receipt(flagged, "call-1", "OBJ-1", "recon");
        let message = task_message(published.clone());
        assert_eq!(message["status"], "error");
        assert_eq!(message["tool_call_id"], "call-1");
        assert!(message["content"].as_str().unwrap().contains("OBJ-1"));
        assert_eq!(
            receipt(&published).unwrap()["call-1"],
            json!({"task_id":"OBJ-1","subagent_type":"recon"})
        );
    }

    #[test]
    fn non_empty_specialist_result_is_unchanged() {
        let output = task_output("found 2 hosts");
        assert!(!specialist_text_is_empty(&output));
        let message = task_message(flag_empty_result(output, "OBJ-1"));
        assert_eq!(message["status"], "success");
        assert_eq!(message["content"], "found 2 hosts");
    }
}
