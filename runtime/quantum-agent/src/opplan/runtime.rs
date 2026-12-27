//! Protected OPPLAN state and the live battle tracker shown on each model turn.

use std::sync::Arc;

use quantum_agent_harness::agents::{Fut, HookOut, Middleware, ModelCall, ModelResult, Next};
use quantum_agent_harness::backends::BackendCx;
use quantum_agent_harness::prelude::{BackendRef, CVal, Channel, Fail, StateKey, messages};
use serde_json::{Map, Value, json};

use super::{
    Objective, ObjectiveOutcome, ObjectiveStatus, PlanFact, graph::inspect_plan, persist,
    status::format_status,
};

const PROTECTED: &[&str] = &[
    "objectives",
    "threat_profile",
    "plan_revision",
    "plan_facts",
    "delegation_failure_events",
    "delegation_failure_handled",
    "opplan_status_anchors",
];

const ANCHORS_KEY: &str = "opplan_status_anchors";

fn render_status_block(
    state: &Map<String, Value>,
    max_rows: isize,
) -> Result<Option<String>, Fail> {
    let Some(objectives) = state
        .get("objectives")
        .and_then(Value::as_array)
        .filter(|rows| !rows.is_empty())
    else {
        return Ok(None);
    };
    let typed = objectives
        .iter()
        .cloned()
        .map(serde_json::from_value::<Objective>)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| Fail::Py("ValueError", error.to_string()))?;
    let facts = state
        .get("plan_facts")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .map(serde_json::from_value::<PlanFact>)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| Fail::Py("ValueError", error.to_string()))?;
    let inspection = inspect_plan(&typed, &facts);
    let text = |key| state.get(key).and_then(Value::as_str).unwrap_or("");
    let mut block = format_status(
        objectives,
        text("engagement_name"),
        text("threat_profile"),
        Some(&inspection.status_ready_ids),
        max_rows,
    );
    block.push_str(&format!(
        "\nPlan revision: {}",
        state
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
    Ok(Some(block))
}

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

fn failure_events_channel() -> StateKey {
    Channel::BinOp {
        reducer: Arc::new(|current: &CVal, update: &CVal| {
            let mut merged = current.to_value().as_object().cloned().unwrap_or_default();
            let Some(incoming) = update.to_value().as_object().cloned() else {
                return Err(Fail::Py(
                    "ValueError",
                    "delegation_failure_events must be an object".into(),
                ));
            };
            for (call_id, event) in incoming {
                if let Some(existing) = merged.get(&call_id)
                    && existing != &event
                {
                    return Err(Fail::Py(
                        "ValueError",
                        format!("delegation failure call {call_id} changed identity"),
                    ));
                }
                merged.insert(call_id, event);
            }
            Ok(CVal::json(Value::Object(merged)))
        }),
        init: None,
    }
    .into()
}

fn handled_failures_channel() -> StateKey {
    Channel::BinOp {
        reducer: Arc::new(|current: &CVal, update: &CVal| {
            let mut merged = current.to_value().as_object().cloned().unwrap_or_default();
            if let Some(incoming) = update.to_value().as_object() {
                merged.extend(incoming.clone());
            }
            Ok(CVal::json(Value::Object(merged)))
        }),
        init: None,
    }
    .into()
}

fn stop_failed_delegation(detail: impl AsRef<str>) -> HookOut {
    Some(vec![
        ("jump_to".into(), json!("end")),
        (
            "messages".into(),
            json!([messages::ai(
                format!("[SUBAGENT_FAILURE] {}", detail.as_ref()),
                None,
                &[]
            )]),
        ),
    ])
}

fn pending_failures(state: &Map<String, Value>) -> Map<String, Value> {
    let events = state
        .get("delegation_failure_events")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let handled = state
        .get("delegation_failure_handled")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    events
        .into_iter()
        .filter(|(call_id, _)| !handled.contains_key(call_id))
        .collect()
}

async fn failure_record_already_saved(
    backend: &BackendRef,
    state: &Map<String, Value>,
    ctx: &quantum_agent_harness::quantum_agent::runtime::NodeCtx,
    plan: &super::Opplan,
) -> bool {
    let snapshot = Value::Object(state.clone());
    let mut cx = BackendCx::new(&snapshot, ctx.store(), ctx.context().cloned());
    let Ok(read) = backend
        .read(&mut cx, persist::VIRTUAL_PATH, 0, 1_000_000)
        .await
    else {
        return false;
    };
    let Some(content) = read.content.filter(|_| read.error.is_none()) else {
        return false;
    };
    let Ok(disk) = serde_json::from_str::<Value>(&content) else {
        return false;
    };
    let mut objectives: Vec<_> = plan.objectives.iter().collect();
    objectives.sort_by(|left, right| left.id.cmp(&right.id));
    disk.get("revision").and_then(Value::as_u64) == Some(plan.revision)
        && disk.get("engagement_name").and_then(Value::as_str)
            == Some(plan.engagement_name.as_str())
        && disk.get("threat_profile").and_then(Value::as_str) == Some(plan.threat_profile.as_str())
        && disk.get("facts") == Some(&json!(plan.facts))
        && disk.get("objectives") == Some(&json!(objectives))
}

async fn record_delegation_failures(
    backend: Option<&BackendRef>,
    state: &Map<String, Value>,
    ctx: &quantum_agent_harness::quantum_agent::runtime::NodeCtx,
) -> Result<HookOut, Fail> {
    let pending = pending_failures(state);
    if pending.is_empty() {
        return Ok(None);
    }
    let Some(backend) = backend else {
        return Ok(stop_failed_delegation(
            "OPPLAN failure record was not saved: no engagement workspace backend is configured",
        ));
    };
    let mut plan = match persist::from_state(&Value::Object(state.clone())) {
        Ok(plan) => plan,
        Err(error) => {
            return Ok(stop_failed_delegation(format!(
                "invalid OPPLAN record: {error}"
            )));
        }
    };
    let mut changed = false;
    for (call_id, event) in &pending {
        let Some(task_id) = event.get("task_id").and_then(Value::as_str) else {
            return Ok(stop_failed_delegation(format!(
                "Failure receipt {call_id} is missing task_id."
            )));
        };
        let Some(target) = plan.objectives.iter_mut().find(|row| row.id == task_id) else {
            return Ok(stop_failed_delegation(format!(
                "Objective {task_id} disappeared before failure could be recorded."
            )));
        };
        match target.status {
            ObjectiveStatus::Pending | ObjectiveStatus::InProgress => {
                target.status = ObjectiveStatus::Blocked;
                target.outcome = Some(ObjectiveOutcome::InfrastructureError);
                changed = true;
            }
            ObjectiveStatus::Blocked => {}
            status => {
                return Ok(stop_failed_delegation(format!(
                    "Objective {task_id} is {status:?}; the specialist failure could not be recorded as blocked."
                )));
            }
        }
        let prior = target.notes.trim().to_owned();
        let detail =
            format!("Specialist execution failed in task call {call_id}; inspect the task result.");
        if !prior.contains(&detail) {
            target.notes = format!("{prior}\n{detail}").trim().to_owned();
            changed = true;
        }
    }
    let mut files = None;
    if changed {
        let revision = state
            .get("plan_revision")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        if revision < 1 {
            return Ok(stop_failed_delegation(
                "Versioned OPPLAN is required to record the failure.",
            ));
        }
        let inspection = inspect_plan(&plan.objectives, &plan.facts);
        if !inspection.issues.is_empty() {
            return Ok(stop_failed_delegation(
                "Blocking the failed objective would invalidate the OPPLAN.",
            ));
        }
        plan.revision = revision + 1;
        match persist::save(
            backend,
            &Value::Object(state.clone()),
            ctx.store(),
            ctx.context().cloned(),
            &plan,
            revision,
        )
        .await
        {
            Ok(pending_files) => files = pending_files,
            Err(_) if failure_record_already_saved(backend, state, ctx, &plan).await => {}
            Err(error) => {
                return Ok(stop_failed_delegation(format!(
                    "OPPLAN failure record was not saved: {error}"
                )));
            }
        }
    }
    let handled: Map<String, Value> = pending
        .keys()
        .map(|call_id| (call_id.clone(), json!(true)))
        .collect();
    let mut update = stop_failed_delegation(
        "Specialist execution failed. The affected objective is blocked; review the task result before an explicit retry.",
    )
    .unwrap_or_default();
    if changed {
        update.push((
            "objectives".into(),
            serde_json::to_value(&plan.objectives)
                .map_err(|error| Fail::Py("ValueError", error.to_string()))?,
        ));
        update.push(("plan_revision".into(), json!(plan.revision)));
    }
    update.push(("delegation_failure_handled".into(), Value::Object(handled)));
    if let Some(files) = files {
        update.push(("files".into(), files));
    }
    Ok(Some(update))
}

pub struct OpplanStateMiddleware {
    max_rows: isize,
    backend: Option<BackendRef>,
}

impl Default for OpplanStateMiddleware {
    fn default() -> Self {
        Self {
            max_rows: std::env::var("DECEPTICON_OPPLAN_MAX_ROWS")
                .ok()
                .and_then(|value| value.parse().ok())
                .unwrap_or(40),
            backend: None,
        }
    }
}

impl OpplanStateMiddleware {
    pub fn new(backend: BackendRef) -> Self {
        Self {
            backend: Some(backend),
            ..Self::default()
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
            ("delegation_failure_events".into(), failure_events_channel()),
            (
                "delegation_failure_handled".into(),
                handled_failures_channel(),
            ),
            (ANCHORS_KEY.into(), crate::prefix_anchor::channel()),
        ]
    }

    fn private_keys(&self) -> Vec<String> {
        vec![
            "delegation_failure_events".into(),
            "delegation_failure_handled".into(),
            ANCHORS_KEY.into(),
        ]
    }

    fn omit_from_input(&self) -> Vec<String> {
        PROTECTED.iter().map(|key| (*key).into()).collect()
    }

    fn has_before_model(&self) -> bool {
        true
    }

    fn before_model<'a>(
        &'a self,
        state: &'a Map<String, Value>,
        ctx: &'a quantum_agent_harness::quantum_agent::runtime::NodeCtx,
    ) -> Fut<'a, Result<HookOut, Fail>> {
        Box::pin(async move {
            if let Some(failure_update) =
                record_delegation_failures(self.backend.as_ref(), state, ctx).await?
            {
                return Ok(Some(failure_update));
            }
            let Some(block) = render_status_block(state, self.max_rows)? else {
                return Ok(None);
            };
            Ok(
                crate::prefix_anchor::record_anchor(state, ANCHORS_KEY, block)
                    .map(|entry| vec![entry]),
            )
        })
    }

    fn can_jump_to(&self, hook: &str) -> Vec<&'static str> {
        if hook == "before_model" {
            vec!["end"]
        } else {
            Vec::new()
        }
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
            let Some(block) = render_status_block(&request.state, self.max_rows)? else {
                return next.run(request).await;
            };
            let replayed = crate::prefix_anchor::replay_anchors(
                &request.state,
                &request.messages,
                ANCHORS_KEY,
                Some(&block),
            );
            request.messages = Arc::new(replayed);
            next.run(request).await
        })
    }
}

#[cfg(test)]
mod tests;
