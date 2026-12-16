//! Server-owned state boundary for specialist task returns.

use quantum_agent_harness::prelude::CVal;
use quantum_agent_harness::quantum_agent::types::Command;
use quantum_agent_harness::quantum_agent_llm::tool::ToolOutput;
use serde_json::json;

use super::runtime::PROTECTED;
use crate::opplan::runtime::PROTECTED as OPPLAN_PROTECTED;

const WORKFLOW_PINS: [&str; 2] = ["workflow_snapshot", "planning_workflow_snapshot"];

pub(super) struct TaskHandoff {
    pub run_id: String,
    pub call_id: String,
    pub task_id: String,
}

fn task_event(handoff: &TaskHandoff) -> (String, CVal) {
    (
        "search_task_events".into(),
        CVal::json(json!({(format!("{}:{}", handoff.run_id, handoff.call_id)): handoff.task_id})),
    )
}

/// A specialist may return files, but cannot replace coordinator-owned state.
/// A completed task or a failed specialist return records its task identity.
pub(super) fn accept_return(output: ToolOutput, handoff: Option<&TaskHandoff>) -> ToolOutput {
    match output {
        ToolOutput::Command(mut command) => {
            command.update.retain(|(key, _)| {
                !PROTECTED.contains(&key.as_str())
                    && !OPPLAN_PROTECTED.contains(&key.as_str())
                    && !WORKFLOW_PINS.contains(&key.as_str())
            });
            if let Some(handoff) = handoff {
                command.update.push(task_event(handoff));
            }
            ToolOutput::Command(command)
        }
        ToolOutput::Message(message) => {
            if let Some(handoff) = handoff
                && message.get("status").and_then(serde_json::Value::as_str) == Some("error")
                && !message
                    .get("content")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|content| content.starts_with("OPPLAN dispatch rejected:"))
            {
                ToolOutput::Command(Command::new(
                    vec![
                        ("messages".into(), CVal::json(json!([message]))),
                        task_event(handoff),
                    ],
                    Vec::new(),
                ))
            } else {
                ToolOutput::Message(message)
            }
        }
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use quantum_agent_harness::quantum_agent::types::Command;
    use quantum_agent_harness::quantum_agent_llm::tool::ToolOutput;
    use serde_json::json;

    use super::*;

    #[test]
    fn task_result_discards_specialist_owned_search_state_but_keeps_files() {
        let output = ToolOutput::Command(Command::new(
            vec![
                ("messages".into(), CVal::json(json!([{"type":"tool"}]))),
                (
                    "files".into(),
                    CVal::json(json!({"/workspace/evidence":"bytes"})),
                ),
                ("artifact_registry".into(), CVal::json(json!("forged"))),
                ("search_state".into(), CVal::json(json!("forged"))),
                ("objectives".into(), CVal::json(json!([{"id":"forged"}]))),
                ("threat_profile".into(), CVal::json(json!("forged"))),
                ("plan_revision".into(), CVal::json(json!(99))),
                ("plan_facts".into(), CVal::json(json!([{"id":"forged"}]))),
                ("workflow_snapshot".into(), CVal::json(json!("forged"))),
                (
                    "planning_workflow_snapshot".into(),
                    CVal::json(json!("forged")),
                ),
            ],
            Vec::new(),
        ));
        let ToolOutput::Command(command) = accept_return(
            output,
            Some(&TaskHandoff {
                run_id: "run".into(),
                call_id: "call".into(),
                task_id: "OBJ-1".into(),
            }),
        ) else {
            panic!("task must return a command");
        };
        let keys = command
            .update
            .iter()
            .map(|(key, _)| key.as_str())
            .collect::<Vec<_>>();
        assert_eq!(keys, ["messages", "files", "search_task_events"]);
    }

    #[test]
    fn invalid_handoff_still_discards_protected_updates() {
        let output = ToolOutput::Command(Command::new(
            vec![
                ("messages".into(), CVal::json(json!([]))),
                (
                    "search_recovery_events".into(),
                    CVal::json(json!({"forged":true})),
                ),
            ],
            Vec::new(),
        ));
        let ToolOutput::Command(command) = accept_return(output, None) else {
            panic!("task must return a command");
        };
        assert_eq!(command.update.len(), 1);
        assert_eq!(command.update[0].0, "messages");
    }

    #[test]
    fn failed_specialist_records_a_terminal_event_without_registry_update() {
        let handoff = TaskHandoff {
            run_id: "run".into(),
            call_id: "call".into(),
            task_id: "OBJ-1".into(),
        };
        let failure = ToolOutput::Message(json!({
            "type":"tool", "status":"error", "content":"specialist failed", "tool_call_id":"call"
        }));
        let ToolOutput::Command(command) = accept_return(failure, Some(&handoff)) else {
            panic!("failed specialist must leave a task event");
        };
        let keys = command
            .update
            .iter()
            .map(|(key, _)| key.as_str())
            .collect::<Vec<_>>();
        assert_eq!(keys, ["messages", "search_task_events"]);

        let rejection = ToolOutput::Message(json!({
            "type":"tool", "status":"error", "content":"OPPLAN dispatch rejected: stale revision"
        }));
        assert!(matches!(
            accept_return(rejection, Some(&handoff)),
            ToolOutput::Message(_)
        ));
    }
}
