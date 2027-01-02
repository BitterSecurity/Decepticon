//! Enforce sequential OPPLAN calls before the agent tool node dispatches them.

use std::collections::BTreeSet;

use quantum_agent_harness::agents::{Fut, HookOut, Middleware, messages::tool_message};
use quantum_agent_harness::prelude::{Fail, messages};
use quantum_agent_harness::quantum_agent::runtime::NodeCtx;
use serde_json::{Map, Value, json};

const OPPLAN_TOOLS: &[&str] = &[
    "select_workflow",
    "update_objective",
    "get_objective",
    "list_objectives",
    "load_opplan",
    "commit_opplan",
    "record_plan_fact",
    "revoke_plan_fact",
];
// Selecting a workflow changes the contract every other plan call is checked against.
const MUTATIONS: &[&str] = &[
    "select_workflow",
    "update_objective",
    "load_opplan",
    "commit_opplan",
    "record_plan_fact",
    "revoke_plan_fact",
];

pub struct OpplanCallGuardMiddleware;

impl Middleware for OpplanCallGuardMiddleware {
    fn name(&self) -> String {
        "OpplanCallGuardMiddleware".into()
    }

    fn has_after_model(&self) -> bool {
        true
    }

    fn after_model<'a>(
        &'a self,
        state: &'a Map<String, Value>,
        _ctx: &'a NodeCtx,
    ) -> Fut<'a, Result<HookOut, Fail>> {
        Box::pin(async move {
            let Some(last_ai) = state
                .get("messages")
                .map(messages::as_list)
                .unwrap_or_default()
                .into_iter()
                .rev()
                .find(messages::is_ai)
            else {
                return Ok(None);
            };
            let calls = messages::tool_calls(&last_ai);
            let plan_calls: Vec<_> = calls
                .iter()
                .filter(|call| OPPLAN_TOOLS.contains(&call.name.as_str()))
                .collect();
            let mut rejected = Vec::new();
            if plan_calls.len() > 1 {
                let names: BTreeSet<_> = plan_calls[1..]
                    .iter()
                    .map(|call| call.name.as_str())
                    .collect();
                let names = names.into_iter().collect::<Vec<_>>().join(", ");
                for call in &plan_calls[1..] {
                    rejected.push(tool_message(
                        json!(format!(
                            "Error: parallel OPPLAN calls ({names}) rejected — re-issue one at a time after the first completes."
                        )),
                        call.id_str(),
                        None,
                        "error",
                    ));
                }
            }
            if plan_calls
                .iter()
                .any(|call| MUTATIONS.contains(&call.name.as_str()))
            {
                for call in &calls {
                    if call.name == "task" {
                        rejected.push(tool_message(
                            json!("Error: task() cannot run in the same model step as an OPPLAN mutation. Re-issue task() after the plan tool completes."),
                            call.id_str(),
                            None,
                            "error",
                        ));
                    }
                }
            }
            Ok((!rejected.is_empty()).then(|| vec![("messages".into(), json!(rejected))]))
        })
    }
}

#[cfg(test)]
mod tests;
