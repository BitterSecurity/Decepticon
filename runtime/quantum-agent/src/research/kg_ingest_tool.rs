//! Workspace-backed KG ingestion for Quantum agents.
//!
//! The host supplies the engagement-scoped backend and trusted writer. This
//! module never opens a host path or runs a scanner.

use std::str::FromStr;
use std::sync::Arc;

use quantum_agent_harness::backends::{BackendCx, DownloadResponse};
use quantum_agent_harness::prelude::{BackendRef, Fail, ToolRef, tool_fn};
use serde_json::{Value, json};

use super::kg_candidate::engagement;
use super::kg_ingest::{self, ParsedScan, ScannerKind};
use super::kg_record::{IngestWriter, Neo4jObservationStore};
use crate::workspace::WorkspaceScope;

const MAX_ARTIFACT_BYTES: usize = 16 * 1024 * 1024;
const AVAILABLE: &[&str] = &[
    "api_spec",
    "httpx_jsonl",
    "nmap_xml",
    "nuclei_jsonl",
    "sarif",
];

struct TrustedProvenance<'a> {
    role: &'a str,
    episode: &'a str,
}

fn artifact_path(path: &str) -> Result<&str, &'static str> {
    if path.len() > 4096
        || !path.starts_with("/workspace/")
        || path.contains('\\')
        || path.chars().any(char::is_control)
        || path
            .split('/')
            .skip(1)
            .any(|segment| segment.is_empty() || segment == "." || segment == "..")
    {
        return Err("path must name a file beneath /workspace without traversal");
    }
    Ok(path)
}

fn with_summary(scanner_kind: &str, path: &str, summary: &Value) -> Value {
    let mut output = json!({"scanner":scanner_kind,"path":path});
    if let Some(fields) = summary.as_object() {
        for (key, value) in fields {
            output[key] = value.clone();
        }
    }
    output
}

fn error(scanner_kind: &str, path: &str, message: impl Into<String>) -> Value {
    json!({"scanner":scanner_kind,"path":path,"error":message.into()})
}

fn owned_engagement(cx: &BackendCx) -> Result<&str, String> {
    let name = cx
        .state
        .get("engagement_name")
        .and_then(Value::as_str)
        .ok_or("trusted engagement name is missing")?;
    if name != name.trim() {
        return Err("trusted engagement label is invalid".into());
    }
    let graph_name = engagement(&cx.state)?;
    if graph_name != name
        || cx
            .state
            .get("kg_engagement")
            .is_some_and(|value| value.as_str() != Some(name))
    {
        return Err("kg_engagement does not match engagement_name".into());
    }
    let workspace = cx
        .state
        .get("workspace_path")
        .and_then(Value::as_str)
        .ok_or("engagement workspace is missing")?;
    if workspace != "/workspace" && workspace != format!("/workspace/{name}") {
        return Err("engagement workspace mismatch".into());
    }
    if let Some(context) = cx.context.as_ref() {
        let object = context.as_object().ok_or("run config is invalid")?;
        if let Some(configurable) = object.get("configurable") {
            let fields = configurable.as_object().ok_or("run config is invalid")?;
            for (key, expected) in [
                ("engagement_name", name),
                ("kg_engagement", graph_name),
                ("workspace_path", workspace),
            ] {
                if fields
                    .get(key)
                    .is_some_and(|value| value.as_str() != Some(expected))
                {
                    return Err("run config and engagement state mismatch".into());
                }
            }
        }
    }
    Ok(graph_name)
}

fn parse_error_summary(kind: Option<ScannerKind>, message: String) -> Value {
    match kind {
        Some(ScannerKind::NmapXml) if message.starts_with("nmap xml parse failed:") => {
            json!({"error":message,"hosts":0,"services":0})
        }
        Some(ScannerKind::Sarif) if message.starts_with("sarif parse failed:") => {
            json!({"error":message,"ingested":0})
        }
        None if message.starts_with("API document parse failed:") => {
            json!({"error":message,"operations":0})
        }
        _ => json!({"error":format!("adapter failure: {message}")}),
    }
}

fn downloaded_content(
    response: DownloadResponse,
    path: &str,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    if response.path != path {
        return Err("workspace backend returned a different path".into());
    }
    if let Some(error) = response.error {
        return Err(format!("workspace download failed: {error}"));
    }
    let content = response
        .content
        .ok_or("workspace backend returned no file content")?;
    if content.len() > max_bytes {
        return Err(format!("artifact exceeds the {max_bytes}-byte limit"));
    }
    Ok(content)
}

async fn ingest(
    scanner_kind: &str,
    path: &str,
    backend: &BackendRef,
    writer: &dyn IngestWriter,
    cx: &mut BackendCx,
    provenance: TrustedProvenance<'_>,
    max_bytes: usize,
) -> Value {
    let engagement = match owned_engagement(cx) {
        Ok(engagement) => engagement.to_owned(),
        Err(error) => return self::error(scanner_kind, path, error),
    };
    let kind = if scanner_kind == "api_spec" {
        None
    } else {
        match ScannerKind::from_str(scanner_kind) {
            Ok(kind) => Some(kind),
            Err(_) => {
                return json!({
                    "error":format!("unknown scanner_kind: '{scanner_kind}'"),
                    "available":AVAILABLE,
                });
            }
        }
    };
    let path = match artifact_path(path) {
        Ok(path) => path,
        Err(error) => return self::error(scanner_kind, path, error),
    };
    let scope = match WorkspaceScope::new(
        cx.state.get("workspace_path").and_then(Value::as_str),
        false,
    ) {
        Ok(scope) => scope,
        Err(error) => return self::error(scanner_kind, path, error),
    };
    // The Backend exposes virtual paths even when the caller supplied the
    // accepted already-scoped absolute form.
    let virtual_path = match scope
        .real(Some(path))
        .ok()
        .and_then(|real| scope.virtual_path(&real))
    {
        Some(virtual_path) => virtual_path,
        None => return self::error(scanner_kind, path, "invalid workspace artifact path"),
    };
    let (parent, _) = virtual_path
        .rsplit_once('/')
        .expect("validated absolute file path");
    let listing = match backend.ls(cx, parent).await {
        Ok(listing) => listing,
        Err(error) => {
            return self::error(
                scanner_kind,
                path,
                format!("workspace listing failed: {error}"),
            );
        }
    };
    if let Some(error) = listing.error {
        return self::error(
            scanner_kind,
            path,
            format!("workspace listing failed: {error}"),
        );
    }
    let Some(info) = listing
        .entries
        .unwrap_or_default()
        .into_iter()
        .find(|entry| entry.path == virtual_path && !entry.is_dir)
    else {
        return json!({"error":format!("file not found: {path}"),"scanner":scanner_kind});
    };
    if info.size > max_bytes as u64 {
        return self::error(
            scanner_kind,
            path,
            format!("artifact exceeds the {max_bytes}-byte limit"),
        );
    }
    let requested = [virtual_path.clone()];
    let downloaded = backend.download_files(cx, &requested).await;
    if downloaded.len() != 1 {
        return self::error(
            scanner_kind,
            path,
            "workspace backend returned an invalid file count",
        );
    }
    let response = downloaded
        .into_iter()
        .next()
        .expect("checked response count");
    let content = match downloaded_content(response, &virtual_path, max_bytes) {
        Ok(content) => content,
        Err(error) => return self::error(scanner_kind, path, error),
    };
    let parsed: ParsedScan = match kind {
        Some(kind) => kg_ingest::parse(kind, &content),
        None => kg_ingest::parse_api_spec(path, &content),
    }
    .unwrap_or_else(|error| ParsedScan {
        observations: Vec::new(),
        summary: parse_error_summary(kind, error),
    });
    let mut output = with_summary(scanner_kind, path, &parsed.summary);
    if parsed.summary.get("error").is_some() || parsed.observations.is_empty() {
        return output;
    }
    match writer
        .record_parsed(
            &parsed.observations,
            &engagement,
            provenance.role,
            provenance.episode,
        )
        .await
    {
        Ok(records) => output["records"] = records,
        Err(error) => return self::error(scanner_kind, path, format!("adapter failure: {error}")),
    }
    output
}

fn tool_with_writer(
    backend: BackendRef,
    writer: Arc<dyn IngestWriter>,
    created_by: String,
) -> Result<ToolRef, String> {
    if created_by.trim().is_empty() {
        return Err("created_by must be a non-empty trusted role".into());
    }
    Ok(tool_fn(
        "kg_ingest",
        "Ingest an artifact from this engagement's workspace into the graph.",
        json!({"type":"object","properties":{
            "scanner_kind":{"type":"string"},"path":{"type":"string"}
        },"required":["scanner_kind","path"]}),
        move |args, runtime| {
            let backend = backend.clone();
            let writer = writer.clone();
            let created_by = created_by.clone();
            async move {
                let scanner_kind = args
                    .get("scanner_kind")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let path = args.get("path").and_then(Value::as_str).unwrap_or("");
                let episode = if runtime.tool_call_id.is_empty() {
                    "no-tool-call-id"
                } else {
                    &runtime.tool_call_id
                };
                let mut cx = BackendCx::new(
                    &runtime.state,
                    runtime.store(),
                    runtime.ctx.context().cloned(),
                );
                let output = ingest(
                    scanner_kind,
                    path,
                    &backend,
                    writer.as_ref(),
                    &mut cx,
                    TrustedProvenance {
                        role: &created_by,
                        episode,
                    },
                    MAX_ARTIFACT_BYTES,
                )
                .await;
                Ok::<_, Fail>(Value::String(output.to_string()))
            }
        },
    )
    .into_ref())
}

/// Build an unregistered KG ingestion tool with host-owned workspace and role.
/// The host must pass its engagement-scoped OpenShell backend for production.
pub fn neo4j_tool(
    backend: BackendRef,
    writer: Arc<Neo4jObservationStore>,
    role: String,
) -> Result<ToolRef, String> {
    tool_with_writer(backend, writer, role)
}

#[cfg(test)]
mod tests;
