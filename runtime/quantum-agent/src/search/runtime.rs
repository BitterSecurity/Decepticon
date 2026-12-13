//! Protected coordinator checkpoint channels for the Python search contract.

use std::sync::Arc;

use indexmap::IndexMap;
use quantum_agent_harness::agents::Middleware;
use quantum_agent_harness::prelude::{CVal, Channel, Fail, StateKey};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::{SearchEvents, merge_search_events};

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
}

#[cfg(test)]
mod tests;
