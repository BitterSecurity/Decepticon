//! Retryable filesystem projections. The checkpoint remains the single-writer authority.

use std::fmt;

use quantum_agent_harness::backends::BackendCx;
use quantum_agent_harness::prelude::BackendRef;
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::model::{ArtifactKind, ArtifactRegistry, InformationLogEntry, InformationLogProjection};
use super::render::render_info_log;

pub const REGISTRY_PATH: &str = "plan/artifact-registry.json";
pub const INFO_PATH: &str = "findings/info_observations-and-negative-results.md";

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MaterializationError {
    pub path: String,
    pub detail: String,
}

impl MaterializationError {
    fn new(path: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            detail: detail.into(),
        }
    }
}

impl fmt::Display for MaterializationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Cannot materialize {}: {}", self.path, self.detail)
    }
}

impl std::error::Error for MaterializationError {}

fn workspace_path(relative: &str) -> String {
    format!("/workspace/{relative}")
}

pub fn dump_indent2<T: Serialize>(value: &T) -> Result<Vec<u8>, MaterializationError> {
    let mut buffer = Vec::new();
    let formatter = serde_json::ser::PrettyFormatter::with_indent(b"  ");
    let mut serializer = serde_json::Serializer::with_formatter(&mut buffer, formatter);
    value
        .serialize(&mut serializer)
        .map_err(|error| MaterializationError::new(REGISTRY_PATH, error.to_string()))?;
    Ok(buffer)
}

async fn upload(
    backend: &BackendRef,
    cx: &mut BackendCx,
    relative: &str,
    content: Vec<u8>,
) -> Result<(), MaterializationError> {
    let path = workspace_path(relative);
    let files = [(path, content)];
    let Some(upload) = backend.upload_files(cx, &files) else {
        return Err(MaterializationError::new(
            relative,
            "upload_files unsupported",
        ));
    };
    let responses = upload.await;
    if responses.len() != 1 || responses[0].error.is_some() {
        let detail = responses
            .first()
            .and_then(|response| response.error.clone())
            .unwrap_or_else(|| format!("{responses:?}"));
        return Err(MaterializationError::new(relative, detail));
    }
    Ok(())
}

async fn snapshot(
    backend: &BackendRef,
    cx: &mut BackendCx,
    relative: &str,
    content: Vec<u8>,
) -> Result<(), MaterializationError> {
    let path = workspace_path(relative);
    let responses = backend
        .download_files(cx, std::slice::from_ref(&path))
        .await;
    if responses.len() != 1 {
        return Err(MaterializationError::new(
            relative,
            "Missing download response",
        ));
    }
    let response = &responses[0];
    match response.error.as_deref() {
        Some("file_not_found") => upload(backend, cx, relative, content).await,
        Some(error) => Err(MaterializationError::new(relative, error)),
        None => {
            let existing = response.content.as_deref().unwrap_or(&[]);
            if existing == content.as_slice() {
                Ok(())
            } else if content.starts_with(existing) && snapshot_prefix_matches(existing, &content) {
                // Recover a truncated leftover only when it is a prefix of this revision.
                upload(backend, cx, relative, content).await
            } else {
                Err(MaterializationError::new(
                    relative,
                    "Immutable snapshot differs",
                ))
            }
        }
    }
}

fn snapshot_prefix_matches(existing: &[u8], content: &[u8]) -> bool {
    if existing.is_empty() {
        return true;
    }
    let Ok(parsed) = serde_json::from_slice::<Value>(existing) else {
        return true;
    };
    let Ok(expected) = serde_json::from_slice::<Value>(content) else {
        return false;
    };
    ["document_uuid", "revision"].iter().all(|key| {
        parsed
            .get(*key)
            .is_none_or(|value| expected.get(*key) == Some(value))
    })
}

fn relative_publication_path(path: &str) -> Option<String> {
    let mut text = path.replace('\\', "/");
    if let Some(stripped) = text.strip_prefix('/') {
        text = stripped.to_string();
    }
    if let Some(stripped) = text.strip_prefix("workspace/") {
        text = stripped.to_string();
    }
    for marker in [
        "plan/artifacts/",
        "findings/",
        "plan/hypotheses/",
        "plan/attack-plans/",
        "report/",
    ] {
        if let Some(index) = text.find(marker) {
            return Some(text[index..].to_string());
        }
    }
    None
}

fn checkpoint_publication_paths(registry: &ArtifactRegistry) -> Vec<String> {
    let mut paths = Vec::new();
    for artifact in registry.artifacts.values() {
        for revision in &artifact.revisions {
            paths.push(format!(
                "plan/artifacts/{}/{:06}.json",
                artifact.document_uuid, revision.revision
            ));
            if artifact.draft.kind != ArtifactKind::InfoEntry {
                paths.push(revision.relative_path.clone());
            }
        }
        paths.extend(artifact.aliases.iter().cloned());
    }
    if registry.artifacts.values().any(|artifact| {
        artifact.draft.kind == ArtifactKind::InfoEntry && !artifact.revisions.is_empty()
    }) {
        paths.push(INFO_PATH.to_string());
    }
    paths
}

async fn glob_publication_files(
    backend: &BackendRef,
    cx: &mut BackendCx,
    pattern: &str,
    path: &str,
) -> Result<Vec<String>, MaterializationError> {
    let listed = || MaterializationError::new(REGISTRY_PATH, "Cannot list existing artifacts");
    let result = backend
        .glob(cx, pattern, Some(path))
        .await
        .map_err(|_| listed())?;
    if result.truncated {
        return Err(listed());
    }
    if let Some(error) = result.error.as_deref() {
        let detail = error.to_ascii_lowercase();
        if detail.contains("not found") || detail.contains("path_not_found") {
            return Ok(Vec::new());
        }
        return Err(listed());
    }
    Ok(result
        .matches
        .into_iter()
        .filter(|item| !item.is_dir)
        .filter_map(|item| relative_publication_path(&item.path))
        .collect())
}

async fn require_unproven_registry_recovery(
    registry: &ArtifactRegistry,
    backend: &BackendRef,
    cx: &mut BackendCx,
) -> Result<(), MaterializationError> {
    let mut existing = glob_publication_files(backend, cx, "**/*.json", "/plan/artifacts").await?;
    existing.extend(glob_publication_files(backend, cx, "**/*.md", "/findings").await?);
    existing.extend(glob_publication_files(backend, cx, "**/*.md", "/plan").await?);
    existing.extend(glob_publication_files(backend, cx, "**/*.md", "/report").await?);
    let covered = checkpoint_publication_paths(registry);
    let info_prefix = format!("plan/artifacts/{}/", registry.information_log_uuid);
    if existing
        .iter()
        .any(|path| !covered.iter().any(|item| item == path) && !path.starts_with(&info_prefix))
    {
        return Err(MaterializationError::new(
            REGISTRY_PATH,
            "Cannot read existing registry",
        ));
    }
    Ok(())
}

fn posix_dirname(path: &str) -> &str {
    path.rsplit_once('/').map(|(dir, _)| dir).unwrap_or("")
}

fn posix_relpath(path: &str, start: &str) -> String {
    let path_parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
    let start_parts: Vec<&str> = start.split('/').filter(|part| !part.is_empty()).collect();
    let mut index = 0;
    while index < path_parts.len()
        && index < start_parts.len()
        && path_parts[index] == start_parts[index]
    {
        index += 1;
    }
    let mut parts = vec![".."; start_parts.len() - index];
    parts.extend_from_slice(&path_parts[index..]);
    if parts.is_empty() {
        ".".into()
    } else {
        parts.join("/")
    }
}

// Treat workspace data only as a veto. Never import paths or operations
// from a potentially modified projection into a trusted checkpoint.
async fn require_compatible_registry(
    registry: &ArtifactRegistry,
    backend: &BackendRef,
    cx: &mut BackendCx,
) -> Result<(), MaterializationError> {
    let path = workspace_path(REGISTRY_PATH);
    let responses = backend
        .download_files(cx, std::slice::from_ref(&path))
        .await;
    let invalid = || MaterializationError::new(REGISTRY_PATH, "Cannot read existing registry");
    let [response] = responses.as_slice() else {
        return Err(invalid());
    };
    if response.path != path {
        return Err(invalid());
    }
    match response.error.as_deref() {
        Some("file_not_found") => {
            return require_unproven_registry_recovery(registry, backend, cx).await;
        }
        Some(_) => return Err(invalid()),
        None => {}
    }
    let bytes = response.content.as_deref().unwrap_or(&[]);
    if bytes.is_empty() {
        return require_unproven_registry_recovery(registry, backend, cx).await;
    }
    let previous: ArtifactRegistry = serde_json::from_slice(bytes).map_err(|_| invalid())?;
    previous.validate().map_err(|_| invalid())?;
    let compatible = previous.information_log_uuid == registry.information_log_uuid
        && previous
            .operations
            .iter()
            .all(|(key, receipt)| registry.operations.get(key) == Some(receipt))
        && previous.artifacts.iter().all(|(key, old)| {
            registry.artifacts.get(key).is_some_and(|new| {
                old.document_uuid == new.document_uuid
                    && old.number == new.number
                    && new.revisions.starts_with(&old.revisions)
                    && (new.draft_version > old.draft_version
                        || (new.draft_version == old.draft_version && new.draft == old.draft))
            })
        });
    if !compatible {
        return Err(MaterializationError::new(
            REGISTRY_PATH,
            "Artifact registry conflict",
        ));
    }
    Ok(())
}

/// Write snapshots, views, then the publication envelope. Never claim atomic CAS.
pub async fn materialize(
    registry: &ArtifactRegistry,
    backend: &BackendRef,
    cx: &mut BackendCx,
) -> Result<ArtifactRegistry, MaterializationError> {
    require_compatible_registry(registry, backend, cx).await?;
    for artifact in registry.artifacts.values() {
        for revision in &artifact.revisions {
            let path = format!(
                "plan/artifacts/{}/{:06}.json",
                artifact.document_uuid, revision.revision
            );
            snapshot(backend, cx, &path, dump_indent2(revision)?).await?;
        }
        if !artifact.revisions.is_empty() && artifact.draft.kind != ArtifactKind::InfoEntry {
            let revision = artifact.revisions.last().expect("checked revisions");
            upload(
                backend,
                cx,
                &revision.relative_path,
                revision.markdown.as_bytes().to_vec(),
            )
            .await?;
            for alias in &artifact.aliases {
                let target = posix_relpath(&revision.relative_path, posix_dirname(alias));
                let body = format!("Moved to [{}]({target}).\n", artifact.label);
                upload(backend, cx, alias, body.into_bytes()).await?;
            }
        }
    }

    let mut committed: Vec<_> = registry
        .artifacts
        .values()
        .filter(|artifact| {
            artifact.draft.kind == ArtifactKind::InfoEntry && !artifact.revisions.is_empty()
        })
        .collect();
    committed.sort_by_key(|artifact| artifact.number);
    let entries: Vec<InformationLogEntry> = committed
        .iter()
        .map(|artifact| InformationLogEntry {
            document_uuid: artifact.document_uuid,
            revision: artifact.revision(),
            content_hash: artifact
                .revisions
                .last()
                .expect("filtered revision")
                .content_hash
                .clone(),
        })
        .collect();

    let projection = if entries.is_empty() {
        None
    } else {
        let markdown = render_info_log(registry);
        let revision = entries.iter().map(|entry| entry.revision).sum();
        Some(InformationLogProjection {
            schema_version: 2,
            document_type: "information_log".into(),
            document_uuid: registry.information_log_uuid,
            revision,
            markdown_sha256: format!("{:x}", Sha256::digest(markdown.as_bytes())),
            markdown,
            entries,
        })
    };

    if let Some(projection) = &projection {
        let path = format!(
            "plan/artifacts/{}/{:06}.json",
            projection.document_uuid, projection.revision
        );
        snapshot(backend, cx, &path, dump_indent2(projection)?).await?;
        upload(
            backend,
            cx,
            INFO_PATH,
            projection.markdown.as_bytes().to_vec(),
        )
        .await?;
    }

    let mut history = registry.information_log_history.clone();
    if let Some(previous) = &registry.information_log
        && history
            .iter()
            .all(|prior| prior.revision != previous.revision)
    {
        history.push(previous.clone());
    }
    if let Some(projection) = &projection
        && history
            .iter()
            .all(|prior| prior.revision != projection.revision)
    {
        history.push(projection.clone());
    }

    let mut result = registry.clone();
    result.materialized = true;
    result.information_log = projection;
    result.information_log_history = history;
    upload(backend, cx, REGISTRY_PATH, dump_indent2(&result)?).await?;
    Ok(result)
}

pub fn pending_files(cx: &BackendCx) -> Option<Value> {
    (!cx.pending.is_empty()).then(|| Value::Object(cx.pending.clone()))
}
