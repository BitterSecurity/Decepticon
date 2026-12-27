//! SARIF transfer through the run's own sandbox and graph partition.
//!
//! Ports `middleware/scoped_reporting_io.py`; `render_sarif_scoped` lives with the
//! renderer in [`super::sarif`]. The caller passes the trusted run state and
//! config. The live `kg_ingest` tool does not use [`ingest_sarif_scoped`].

use quantum_agent_harness::backends::BackendCx;
use quantum_agent_harness::prelude::{BackendRef, Fail};
use serde_json::{Map, Value, json};

use super::kg::valid_engagement;
use crate::kg::store::KgClient;
use crate::python_file::decode_utf8;
use crate::python_json::{JsonError, loads};
use crate::python_tool::python_error;
use crate::python_value::no_attribute;
use crate::research::kg_ingest::sarif_document;
use crate::workspace::WorkspaceScope;

const MAX_IMPORT_BYTES: usize = 64 * 1024;

/// The trusted names of a run: its label, graph partition and workspace.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnedScope {
    pub engagement_name: String,
    pub graph_label: String,
    pub workspace: String,
}

fn scope_error(message: impl Into<String>) -> Fail {
    python_error("ReportingScopeError", message)
}

/// Rejects a run config that names another scope than the run state.
fn check_config(config: &Value, scope: &OwnedScope) -> Result<(), String> {
    let Some(config) = config.as_object() else {
        return Err("run config invalid".into());
    };
    let configurable = match config.get("configurable") {
        Some(value) => value
            .as_object()
            .ok_or_else(|| "run config invalid".to_string())?,
        None => config,
    };
    for (key, expected) in [
        ("engagement_name", &scope.engagement_name),
        ("kg_engagement", &scope.graph_label),
        ("workspace_path", &scope.workspace),
    ] {
        if configurable
            .get(key)
            .is_some_and(|found| found.as_str() != Some(expected.as_str()))
        {
            return Err("run config and engagement state mismatch".into());
        }
    }
    Ok(())
}

/// The scope of a run, or why its state or config cannot be trusted.
pub fn resolve_owned_scope(state: &Value, config: Option<&Value>) -> Result<OwnedScope, String> {
    let Some(state) = state.as_object() else {
        return Err("trusted engagement state missing".into());
    };
    let Some(label) = state.get("engagement_name").and_then(Value::as_str) else {
        return Err("trusted engagement label invalid".into());
    };
    let graph_label = match state.get("kg_engagement") {
        Some(value) => value
            .as_str()
            .ok_or_else(|| "trusted engagement label invalid".to_string())?,
        None => label,
    };
    for value in [label, graph_label] {
        if value != value.trim() || !valid_engagement(value) {
            return Err("trusted engagement label invalid".into());
        }
    }
    let Some(workspace) = state.get("workspace_path").and_then(Value::as_str) else {
        return Err("engagement workspace mismatch".into());
    };
    if workspace != "/workspace" && workspace != format!("/workspace/{label}") {
        return Err("engagement workspace mismatch".into());
    }
    let scope = OwnedScope {
        engagement_name: label.to_owned(),
        graph_label: graph_label.to_owned(),
        workspace: workspace.to_owned(),
    };
    if let Some(config) = config {
        check_config(config, &scope)?;
    }
    Ok(scope)
}

/// Reads one file of the run's workspace, up to 64 KiB.
async fn read_scoped(
    path: &str,
    scope: &OwnedScope,
    backend: &BackendRef,
    cx: &mut BackendCx,
) -> Result<Vec<u8>, Fail> {
    let refused = |message| python_error("ValueError", message);
    let workspace = WorkspaceScope::new(Some(&scope.workspace), false)
        .map_err(|error| refused(error.to_string()))?;
    let real_path = workspace
        .real(Some(path).filter(|path| !path.is_empty()))
        .map_err(refused)?;
    let mut replies = backend
        .download_files(cx, std::slice::from_ref(&real_path))
        .await;
    let reply = replies.pop().filter(|reply| reply.path == real_path);
    let (Some(reply), true) = (reply, replies.is_empty()) else {
        return Err(scope_error("sandbox read response mismatch"));
    };
    if let Some(error) = reply.error.filter(|error| !error.is_empty()) {
        return Err(scope_error(format!("sandbox read failed: {error}")));
    }
    let content = reply
        .content
        .ok_or_else(|| scope_error("sandbox read returned no content"))?;
    if content.len() > MAX_IMPORT_BYTES {
        return Err(scope_error("SARIF input exceeds 64 KiB"));
    }
    Ok(content)
}

/// Records the findings of decoded SARIF text and describes what was done.
async fn ingest_text(
    text: &str,
    client: &KgClient,
    engagement: &str,
    created_by: &str,
    source_episode_id: &str,
) -> Result<Value, Fail> {
    let data = match loads(text) {
        Ok(data) => data,
        Err(error) if error.is_decode_error() => {
            return Ok(json!({"error": format!("sarif parse failed: {error}"), "ingested": 0}));
        }
        Err(error) => return Err(JsonError::into(error)),
    };
    if !data.is_object() {
        return Err(no_attribute(&data, "get"));
    }
    let scan = sarif_document(&data);
    let mut summary = scan.summary;
    if !scan.observations.is_empty() {
        summary["records"] = client
            .record_observations(
                &scan.observations,
                engagement,
                created_by,
                source_episode_id,
            )
            .await?;
    }
    Ok(summary)
}

/// Loads a SARIF file from the run's sandbox into the run's graph partition.
pub async fn ingest_sarif_scoped(
    path: &str,
    client: &KgClient,
    state: &Value,
    config: Option<&Value>,
    backend: &BackendRef,
    created_by: &str,
    source_episode_id: &str,
) -> Result<Value, Fail> {
    let scope = resolve_owned_scope(state, config).map_err(scope_error)?;
    let mut cx = BackendCx::new(state, None, config.cloned());
    let content = read_scoped(path, &scope, backend, &mut cx).await?;
    let summary = ingest_text(
        decode_utf8(&content)?,
        client,
        &scope.graph_label,
        created_by,
        source_episode_id,
    )
    .await?;
    let mut reply = Map::from_iter([
        ("scanner".to_owned(), json!("sarif")),
        ("path".to_owned(), json!(path)),
    ]);
    reply.extend(summary.as_object().cloned().unwrap_or_default());
    Ok(Value::Object(reply))
}
