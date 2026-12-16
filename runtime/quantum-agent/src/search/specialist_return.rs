//! Server-owned state boundary for specialist task returns.

use quantum_agent_harness::prelude::CVal;
use quantum_agent_harness::quantum_agent_llm::tool::ToolOutput;
use serde_json::json;

use super::runtime::PROTECTED;

pub(super) struct TaskHandoff {
    pub run_id: String,
    pub call_id: String,
    pub task_id: String,
}

/// A specialist may return files, but cannot replace coordinator-owned state.
/// Only a completed Harness task Command is recorded as a returned task.
pub(super) fn accept_return(output: ToolOutput, handoff: Option<&TaskHandoff>) -> ToolOutput {
    match output {
        ToolOutput::Command(mut command) => {
            command
                .update
                .retain(|(key, _)| !PROTECTED.contains(&key.as_str()));
            if let Some(handoff) = handoff {
                command.update.push((
                    "search_task_events".into(),
                    CVal::json(
                        json!({(format!("{}:{}", handoff.run_id, handoff.call_id)): handoff.task_id}),
                    ),
                ));
            }
            ToolOutput::Command(command)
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
}
