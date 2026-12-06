//! Stable OPPLAN file format and revision-checked backend persistence.

use chrono::{SecondsFormat, Utc};
use quantum_agent_harness::backends::BackendCx;
use quantum_agent_harness::prelude::BackendRef;
use quantum_agent_harness::quantum_agent::store::base::Store;
use serde::Serialize;
use serde_json::{Value, json};

use super::{Objective, ObjectiveStatus, Opplan, PlanFact};

pub const VIRTUAL_PATH: &str = "/workspace/plan/opplan.json";

pub fn from_state(state: &Value) -> Result<Opplan, String> {
    serde_json::from_value(json!({
        "engagement_name": state.get("engagement_name").and_then(Value::as_str).unwrap_or(""),
        "threat_profile": state.get("threat_profile").and_then(Value::as_str).unwrap_or(""),
        "objectives": state.get("objectives").cloned().unwrap_or_else(|| json!([])),
        "revision": state.get("plan_revision").and_then(Value::as_u64).unwrap_or(0),
        "facts": state.get("plan_facts").cloned().unwrap_or_else(|| json!([])),
    }))
    .map_err(|error| error.to_string())
}

#[derive(Serialize)]
struct Summary {
    total: usize,
    pending: usize,
    in_progress: usize,
    completed: usize,
    blocked: usize,
    cancelled: usize,
}

#[derive(Serialize)]
struct FilePayload<'a> {
    schema_version: &'static str,
    saved_at: &'a str,
    engagement_name: &'a str,
    threat_profile: &'a str,
    revision: u64,
    facts: &'a [PlanFact],
    summary: Summary,
    objectives: Vec<&'a Objective>,
}

pub fn file_text(plan: &Opplan, saved_at: &str) -> Result<String, serde_json::Error> {
    let mut objectives: Vec<_> = plan.objectives.iter().collect();
    objectives.sort_by(|left, right| left.id.cmp(&right.id));
    let count = |status| {
        plan.objectives
            .iter()
            .filter(|row| row.status == status)
            .count()
    };
    let payload = FilePayload {
        schema_version: "2",
        saved_at,
        engagement_name: &plan.engagement_name,
        threat_profile: &plan.threat_profile,
        revision: plan.revision,
        facts: &plan.facts,
        summary: Summary {
            total: plan.objectives.len(),
            pending: count(ObjectiveStatus::Pending),
            in_progress: count(ObjectiveStatus::InProgress),
            completed: count(ObjectiveStatus::Completed),
            blocked: count(ObjectiveStatus::Blocked),
            cancelled: count(ObjectiveStatus::Cancelled),
        },
        objectives,
    };
    serde_json::to_string_pretty(&payload)
}

/// Persist before returning a tool Command. The caller must add `files` to the
/// Command when a state-backed backend queues writes in `BackendCx::pending`.
pub async fn save(
    backend: &BackendRef,
    state: &Value,
    store: Option<Store>,
    context: Option<Value>,
    plan: &Opplan,
    expected_revision: u64,
) -> Result<Option<Value>, String> {
    if state
        .get("workspace_path")
        .and_then(Value::as_str)
        .is_none_or(str::is_empty)
        && context
            .as_ref()
            .and_then(|value| {
                value
                    .pointer("/configurable/workspace_path")
                    .or_else(|| value.get("workspace_path"))
            })
            .and_then(Value::as_str)
            .is_none_or(str::is_empty)
    {
        return Err("No engagement workspace backend is configured".into());
    }
    let mut cx = BackendCx::new(state, store, context);
    let read = backend
        .read(&mut cx, VIRTUAL_PATH, 0, 1_000_000)
        .await
        .map_err(|error| error.to_string())?;
    let old = match read.error {
        Some(error) if expected_revision == 0 && is_missing(&error) => None,
        Some(error) => return Err(format!("Cannot compare OPPLAN revision: {error}")),
        None if read.base64
            || read
                .encoding
                .as_deref()
                .is_some_and(|encoding| encoding != "utf-8") =>
        {
            return Err(format!("File '{VIRTUAL_PATH}': expected utf-8 text"));
        }
        None => Some(
            read.content
                .ok_or_else(|| format!("File '{VIRTUAL_PATH}': backend returned no file data"))?,
        ),
    };
    if let Some(content) = &old {
        let disk: Value = serde_json::from_str(content).map_err(|error| error.to_string())?;
        let revision = disk.get("revision").and_then(Value::as_u64).unwrap_or(0);
        if revision != expected_revision {
            return Err(format!(
                "OPPLAN changed on disk: expected revision {expected_revision}, found {revision}"
            ));
        }
    }
    let saved_at = Utc::now().to_rfc3339_opts(SecondsFormat::Secs, false);
    let content = file_text(plan, &saved_at).map_err(|error| error.to_string())?;
    if old.as_deref() != Some(content.as_str()) {
        let error = if let Some(previous) = old {
            backend
                .edit(&mut cx, VIRTUAL_PATH, &previous, &content, false)
                .await
                .error
        } else {
            backend.write(&mut cx, VIRTUAL_PATH, &content).await.error
        };
        if let Some(error) = error {
            return Err(error);
        }
    }
    Ok((!cx.pending.is_empty()).then(|| Value::Object(cx.pending)))
}

pub(crate) fn is_missing(error: &str) -> bool {
    error.contains("file_not_found") || error.to_ascii_lowercase().contains("not found")
}

#[cfg(test)]
mod tests;
