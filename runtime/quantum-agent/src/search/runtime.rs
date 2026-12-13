use std::num::NonZeroU64;
use std::sync::Arc;

use chrono::{SecondsFormat, Utc};
use indexmap::IndexMap;
use quantum_agent_harness::agents::{Fut, HookOut, Middleware};
use quantum_agent_harness::prelude::{CVal, Channel, Fail, StateKey, messages};
use quantum_agent_harness::quantum_agent::runtime::NodeCtx;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::{SearchEvents, SearchSession, merge_search_events};
use crate::workflow::{WorkflowCatalog, WorkflowSelection, WorkflowSnapshot};

pub struct SearchCheckpointMiddleware;

const PROTECTED: [&str; 7] = [
    "artifact_registry",
    "search_state",
    "search_turn_active",
    "search_receipt",
    "search_last_review",
    "search_task_events",
    "search_recovery_events",
];

const CONVERSATION_TOOLS: [&str; 7] = [
    "load_opplan",
    "inspect_artifacts",
    "ls",
    "read_file",
    "glob",
    "grep",
    "ask_user_question",
];

fn search_error(message: impl Into<String>) -> Fail {
    Fail::Py("ValueError", message.into())
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(value) => value.as_f64().is_some_and(|number| number != 0.0),
        Value::String(value) => !value.is_empty(),
        Value::Array(value) => !value.is_empty(),
        Value::Object(value) => !value.is_empty(),
    }
}

fn configurable(context: Option<&Value>) -> Option<&Map<String, Value>> {
    let object = context?.as_object()?;
    match object.get("configurable") {
        Some(config) => config.as_object(),
        None => Some(object),
    }
}

fn internal_human(message: &Value) -> bool {
    messages::msg_type(message) == "human"
        && message
            .pointer("/additional_kwargs/decepticon_internal")
            .and_then(Value::as_bool)
            .unwrap_or(false)
}

fn search_work_in_turn(messages_in_state: &[Value]) -> bool {
    for message in messages_in_state.iter().rev() {
        if messages::msg_type(message) == "human" && !internal_human(message) {
            break;
        }
        if messages::msg_type(message) == "ai"
            && messages::tool_calls(message)
                .iter()
                .any(|call| !CONVERSATION_TOOLS.contains(&call.name.as_str()))
        {
            return true;
        }
    }
    false
}

fn eligible_workflow(
    state: &Map<String, Value>,
    config: Option<&Map<String, Value>>,
) -> Result<bool, Fail> {
    let snapshot = if let Some(pin) = state
        .get("workflow_snapshot")
        .and_then(Value::as_str)
        .filter(|pin| !pin.is_empty())
    {
        let snapshot: WorkflowSnapshot = serde_json::from_str(pin)
            .map_err(|error| search_error(format!("invalid workflow snapshot: {error}")))?;
        snapshot
    } else if state.get("objectives").is_some_and(truthy) {
        return Ok(false);
    } else {
        let selection: WorkflowSelection =
            serde_json::from_value(Value::Object(config.cloned().unwrap_or_default()))
                .map_err(|error| search_error(format!("invalid workflow selection: {error}")))?;
        let catalog = WorkflowCatalog::bundled().map_err(search_error)?;
        let workflow_id = selection.workflow_id.as_deref().unwrap_or("red-team");
        catalog
            .resolve(workflow_id, selection.workflow_version.as_deref())
            .map_err(search_error)?
            .clone()
    };
    let document = snapshot.validate().map_err(search_error)?;
    Ok(document.metadata.search_goal.as_deref() == Some("verified-high"))
}

fn session_update(
    state: &Map<String, Value>,
    config: Option<&Map<String, Value>>,
) -> Result<HookOut, Fail> {
    let policy = config.and_then(|values| values.get("search_policy_version"));
    let explicit_policy = policy == Some(&json!(2));
    if policy.is_some_and(|version| !version.is_null() && !explicit_policy) {
        return Ok(None);
    }
    if !explicit_policy && !eligible_workflow(state, config)? {
        return Ok(None);
    }

    let messages_in_state = state
        .get("messages")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let new_operator_turn = messages_in_state
        .last()
        .is_some_and(|message| messages::msg_type(message) == "human" && !internal_human(message));
    let run_id = config
        .and_then(|values| values.get("search_run_id"))
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty());
    let target_value = config
        .and_then(|values| values.get("target_value"))
        .is_some_and(truthy);
    let target_type = config
        .and_then(|values| values.get("target_type"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let autohunt = target_value && !matches!(target_type, "" | "direct_scope");
    let explicit_search = explicit_policy || run_id.is_some() || autohunt;
    let turn_active = explicit_search
        || (!new_operator_turn
            && (state
                .get("search_turn_active")
                .and_then(Value::as_bool)
                .unwrap_or(false)
                || search_work_in_turn(messages_in_state)));
    let mut updates = vec![("search_turn_active".into(), json!(turn_active))];

    let previous = match state.get("search_state") {
        None | Some(Value::Null) => None,
        Some(Value::String(raw)) if raw.is_empty() => None,
        Some(Value::String(raw)) => Some(
            serde_json::from_str::<SearchSession>(raw)
                .map_err(|error| search_error(format!("invalid search session: {error}")))?,
        ),
        Some(_) => return Err(search_error("invalid search session checkpoint")),
    };
    let selected_run_id = run_id
        .map(str::to_owned)
        .or_else(|| {
            previous.as_ref().and_then(|prior| {
                (!explicit_search || prior.disposition.is_none()).then(|| prior.run_id.clone())
            })
        })
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    if previous
        .as_ref()
        .is_some_and(|prior| prior.run_id == selected_run_id)
    {
        return Ok(Some(updates));
    }
    let thread_id = config
        .and_then(|values| values.get("thread_id"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let mut session = SearchSession::new(
        thread_id,
        selected_run_id,
        Utc::now().to_rfc3339_opts(SecondsFormat::Micros, false),
    );
    session.max_dispatches = match config.and_then(|values| values.get("search_max_dispatches")) {
        None | Some(Value::Null) => None,
        Some(value) => value
            .as_u64()
            .and_then(NonZeroU64::new)
            .ok_or_else(|| search_error("search_max_dispatches must be positive"))
            .map(Some)?,
    };
    updates.push((
        "search_state".into(),
        json!(serde_json::to_string(&session).map_err(|error| search_error(error.to_string()))?),
    ));
    updates.push(("search_receipt".into(), json!("")));
    Ok(Some(updates))
}

fn decode_map<T: DeserializeOwned>(value: &CVal) -> Result<Option<T>, Fail> {
    match value.to_value() {
        Value::Null => Ok(None),
        value => serde_json::from_value(value)
            .map(Some)
            .map_err(|error| Fail::Py("ValueError", error.to_string())),
    }
}

fn event_channel() -> StateKey {
    Channel::BinOp {
        reducer: Arc::new(|current: &CVal, update: &CVal| {
            let left: Option<SearchEvents> = decode_map(current)?;
            let right: Option<SearchEvents> = decode_map(update)?;
            let merged = merge_search_events(left.as_ref(), right.as_ref())
                .map_err(|error| Fail::Py("ValueError", error.to_string()))?;
            Ok(CVal::json(json!(merged)))
        }),
        init: None,
    }
    .into()
}

fn recovery_channel() -> StateKey {
    Channel::BinOp {
        reducer: Arc::new(|current: &CVal, update: &CVal| {
            let mut merged: IndexMap<String, bool> = decode_map(current)?.unwrap_or_default();
            let incoming: IndexMap<String, bool> = decode_map(update)?.unwrap_or_default();
            merged.extend(incoming);
            Ok(CVal::json(json!(merged)))
        }),
        init: None,
    }
    .into()
}

impl Middleware for SearchCheckpointMiddleware {
    fn name(&self) -> String {
        "SearchCheckpointMiddleware".into()
    }

    fn channels(&self) -> Vec<(String, StateKey)> {
        PROTECTED
            .into_iter()
            .map(|key| {
                let channel = match key {
                    "search_task_events" => event_channel(),
                    "search_recovery_events" => recovery_channel(),
                    _ => Channel::LastValue.into(),
                };
                (key.into(), channel)
            })
            .collect()
    }

    fn omit_from_input(&self) -> Vec<String> {
        PROTECTED.into_iter().map(str::to_owned).collect()
    }

    fn has_before_agent(&self) -> bool {
        true
    }

    fn before_agent<'a>(
        &'a self,
        state: &'a Map<String, Value>,
        ctx: &'a NodeCtx,
    ) -> Fut<'a, Result<HookOut, Fail>> {
        Box::pin(async move { session_update(state, configurable(ctx.context())) })
    }
}

#[cfg(test)]
mod tests;
