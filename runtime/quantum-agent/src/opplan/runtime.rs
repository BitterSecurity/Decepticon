//! Protected OPPLAN state and the live battle tracker shown on each model turn.

use std::sync::Arc;

use quantum_agent_harness::agents::{
    Fut, Middleware, ModelCall, ModelResult, Next, content_blocks, system_message,
};
use quantum_agent_harness::prelude::{CVal, Channel, Fail, StateKey};
use serde_json::{Value, json};

use super::{Objective, PlanFact, graph::inspect_plan, status::format_status};

pub(crate) const PROTECTED: &[&str] = &[
    "objectives",
    "threat_profile",
    "plan_revision",
    "plan_facts",
];

fn stable_name_path() -> StateKey {
    Channel::BinOp {
        reducer: Arc::new(|current: &CVal, update: &CVal| {
            Ok(if update.to_value().is_null() {
                current.clone()
            } else {
                update.clone()
            })
        }),
        init: None,
    }
    .into()
}

pub struct OpplanStateMiddleware {
    max_rows: isize,
}

impl Default for OpplanStateMiddleware {
    fn default() -> Self {
        Self {
            max_rows: std::env::var("DECEPTICON_OPPLAN_MAX_ROWS")
                .ok()
                .and_then(|value| value.parse().ok())
                .unwrap_or(40),
        }
    }
}

impl Middleware for OpplanStateMiddleware {
    fn name(&self) -> String {
        "OpplanStateMiddleware".into()
    }

    fn channels(&self) -> Vec<(String, StateKey)> {
        vec![
            ("objectives".into(), Channel::LastValue.into()),
            ("engagement_name".into(), stable_name_path()),
            ("threat_profile".into(), Channel::LastValue.into()),
            ("workspace_path".into(), stable_name_path()),
            ("plan_revision".into(), Channel::LastValue.into()),
            ("plan_facts".into(), Channel::LastValue.into()),
        ]
    }

    fn omit_from_input(&self) -> Vec<String> {
        PROTECTED.iter().map(|key| (*key).into()).collect()
    }

    fn has_wrap_model_call(&self) -> bool {
        true
    }

    fn wrap_model_call<'a>(
        &'a self,
        mut request: ModelCall,
        next: Next<'a>,
    ) -> Fut<'a, Result<ModelResult, Fail>> {
        Box::pin(async move {
            let Some(objectives) = request
                .state
                .get("objectives")
                .and_then(Value::as_array)
                .filter(|rows| !rows.is_empty())
            else {
                return next.run(request).await;
            };
            let typed = objectives
                .iter()
                .cloned()
                .map(serde_json::from_value::<Objective>)
                .collect::<Result<Vec<_>, _>>()
                .map_err(|error| Fail::Py("ValueError", error.to_string()))?;
            let facts = request
                .state
                .get("plan_facts")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .map(serde_json::from_value::<PlanFact>)
                .collect::<Result<Vec<_>, _>>()
                .map_err(|error| Fail::Py("ValueError", error.to_string()))?;
            let inspection = inspect_plan(&typed, &facts);
            let text = |key| request.state.get(key).and_then(Value::as_str).unwrap_or("");
            let mut block = format_status(
                objectives,
                text("engagement_name"),
                text("threat_profile"),
                Some(&inspection.status_ready_ids),
                self.max_rows,
            );
            block.push_str(&format!(
                "\nPlan revision: {}",
                request
                    .state
                    .get("plan_revision")
                    .and_then(Value::as_u64)
                    .unwrap_or(0)
            ));
            if !inspection.issues.is_empty() {
                block.push_str("\nGraph integrity warnings: ");
                block.push_str(
                    &inspection
                        .issues
                        .iter()
                        .map(|issue| issue.describe())
                        .collect::<Vec<_>>()
                        .join("; "),
                );
            }
            let mut blocks = content_blocks(request.system.as_ref());
            blocks.push(json!({"type":"text","text":format!("\n\n{block}")}));
            request.system = Some(system_message(json!(blocks)));
            next.run(request).await
        })
    }
}

#[cfg(test)]
mod tests;
