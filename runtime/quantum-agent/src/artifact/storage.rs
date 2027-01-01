//! Retryable filesystem projections. The checkpoint remains the single-writer authority.

use std::fmt;
use std::fs::OpenOptions;
use std::path::{Path, PathBuf};

use quantum_agent_harness::backends::BackendCx;
use quantum_agent_harness::prelude::BackendRef;
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;

use super::model::{
    Artifact, ArtifactKind, ArtifactRegistry, InformationLogEntry, InformationLogProjection,
    OperationReceipt,
};
use super::render::render_info_log;

static PUBLICATION_LOCK: Mutex<()> = Mutex::const_new(());

const PENDING: &str = "plan/.artifact-registry.pending";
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
    let files = [(path.clone(), content)];
    let Some(upload) = backend.upload_files(cx, &files) else {
        return Err(MaterializationError::new(
            relative,
            "upload_files unsupported",
        ));
    };
    let responses = upload.await;
    if responses.len() != 1 || responses[0].path != path {
        return Err(MaterializationError::new(
            relative,
            "Unconfirmed upload response",
        ));
    }
    if responses[0].error.is_some() {
        let detail = responses
            .first()
            .and_then(|response| response.error.clone())
            .unwrap_or_else(|| format!("{responses:?}"));
        return Err(MaterializationError::new(relative, detail));
    }
    Ok(())
}

async fn snapshot(
    confirmed: bool,
    backend: &BackendRef,
    cx: &mut BackendCx,
    relative: &str,
    content: Vec<u8>,
) -> Result<(), MaterializationError> {
    let path = workspace_path(relative);
    let responses = backend
        .download_files(cx, std::slice::from_ref(&path))
        .await;
    if responses.len() != 1 || responses[0].path != path {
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
            let existing = response
                .content
                .as_deref()
                .ok_or_else(|| MaterializationError::new(relative, "Missing snapshot bytes"))?;
            if existing == content.as_slice() {
                Ok(())
            } else if !confirmed
                && content.starts_with(existing)
                && snapshot_prefix_matches(existing, &content)
            {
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
    for entry in registry
        .information_log_history
        .iter()
        .chain(registry.information_log.iter())
    {
        paths.push(format!(
            "plan/artifacts/{}/{:06}.json",
            entry.document_uuid, entry.revision
        ));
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

fn intent(data: &[u8]) -> Vec<u8> {
    format!("v1:{:x}", Sha256::digest(data)).into_bytes()
}

async fn prepared(
    backend: &BackendRef,
    cx: &mut BackendCx,
    digest: &[u8],
) -> Result<bool, MaterializationError> {
    let path = workspace_path(PENDING);
    let responses = backend
        .download_files(cx, std::slice::from_ref(&path))
        .await;
    let invalid = || MaterializationError::new(PENDING, "Cannot confirm registry preparation");
    let [response] = responses.as_slice() else {
        return Err(invalid());
    };
    if response.path != path {
        return Err(invalid());
    }
    match response.error.as_deref() {
        Some("file_not_found") => Ok(false),
        Some(_) => Err(invalid()),
        None => Ok(response.content.as_deref().ok_or_else(invalid)? == digest),
    }
}

async fn commit_registry(
    backend: &BackendRef,
    cx: &mut BackendCx,
    data: Vec<u8>,
) -> Result<(), MaterializationError> {
    let digest = intent(&data);
    if !prepared(backend, cx, &digest).await? {
        upload(backend, cx, PENDING, digest.clone()).await?;
        if !prepared(backend, cx, &digest).await? {
            return Err(MaterializationError::new(
                PENDING,
                "Unconfirmed registry preparation",
            ));
        }
    }
    upload(backend, cx, REGISTRY_PATH, data).await
}

async fn load_registry(
    checkpoint: &ArtifactRegistry,
    backend: &BackendRef,
    cx: &mut BackendCx,
) -> Result<Option<ArtifactRegistry>, MaterializationError> {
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
            require_unproven_registry_recovery(checkpoint, backend, cx).await?;
            return Ok(None);
        }
        Some(_) => return Err(invalid()),
        None => {}
    }
    let bytes = response.content.as_deref().ok_or_else(invalid)?;
    if bytes.is_empty() {
        require_unproven_registry_recovery(checkpoint, backend, cx).await?;
        return Ok(None);
    }
    let Ok(previous) = serde_json::from_slice::<ArtifactRegistry>(bytes) else {
        // Recover only a prefix of the exact checkpoint. Never hydrate from the marker.
        let mut candidate = checkpoint.clone();
        candidate.materialized = true;
        let data = dump_indent2(&candidate)?;
        if data.starts_with(bytes) && prepared(backend, cx, &intent(&data)).await? {
            require_unproven_registry_recovery(checkpoint, backend, cx).await?;
            return Ok(None);
        }
        return Err(invalid());
    };
    previous.validate().map_err(|_| invalid())?;
    Ok(Some(previous))
}

fn artifact_covers(newer: &Artifact, older: &Artifact) -> bool {
    newer.document_uuid == older.document_uuid
        && newer.number == older.number
        && newer.revisions.starts_with(&older.revisions)
        && (newer.draft_version > older.draft_version
            || (newer.draft_version == older.draft_version && newer.draft == older.draft))
}

fn operation_covered(newer: &ArtifactRegistry, key: &str, receipt: &OperationReceipt) -> bool {
    newer.operations.get(key) == Some(receipt)
        || newer
            .operations
            .get(&format!("{}:{key}", receipt.document_uuid))
            == Some(receipt)
}

fn registry_covers(newer: &ArtifactRegistry, older: &ArtifactRegistry) -> bool {
    older
        .operations
        .iter()
        .all(|(key, receipt)| operation_covered(newer, key, receipt))
        && older.artifacts.iter().all(|(key, old)| {
            newer
                .artifacts
                .get(key)
                .is_some_and(|current| artifact_covers(current, old))
        })
}

fn merge_registries(
    disk: &ArtifactRegistry,
    checkpoint: &ArtifactRegistry,
) -> Result<ArtifactRegistry, MaterializationError> {
    let conflict = || MaterializationError::new(REGISTRY_PATH, "Artifact registry conflict");
    let mut merged = disk.clone();
    for (key, incoming) in &checkpoint.artifacts {
        match merged.artifacts.get(key) {
            None => {
                merged.artifacts.insert(key.clone(), incoming.clone());
            }
            Some(existing) if artifact_covers(incoming, existing) => {
                merged.artifacts.insert(key.clone(), incoming.clone());
            }
            Some(existing) if artifact_covers(existing, incoming) => {}
            Some(_) => return Err(conflict()),
        }
    }
    for (key, receipt) in &disk.operations {
        match checkpoint.operations.get(key) {
            None => {
                merged.operations.insert(key.clone(), receipt.clone());
            }
            Some(prior) if prior == receipt => {}
            Some(_) => {
                merged
                    .operations
                    .insert(format!("{}:{key}", receipt.document_uuid), receipt.clone());
            }
        }
    }
    for (key, receipt) in &checkpoint.operations {
        merged.operations.insert(key.clone(), receipt.clone());
    }
    for (kind, value) in &checkpoint.next_numbers {
        let current = merged.next_numbers.get(kind).copied().unwrap_or(0);
        merged.next_numbers.insert(*kind, current.max(*value));
    }
    merged.materialized = false;
    merged
        .validate()
        .map_err(|_| MaterializationError::new(REGISTRY_PATH, "Artifact registry conflict"))?;
    Ok(merged)
}

fn disk_only_adds_independent_documents(
    disk: &ArtifactRegistry,
    checkpoint: &ArtifactRegistry,
) -> bool {
    let extra = disk
        .artifacts
        .keys()
        .any(|key| !checkpoint.artifacts.contains_key(key));
    extra
        && checkpoint.artifacts.iter().all(|(key, artifact)| {
            disk.artifacts
                .get(key)
                .is_some_and(|current| artifact_covers(current, artifact))
        })
}

fn reconcile_registry(
    checkpoint: &ArtifactRegistry,
    disk: Option<ArtifactRegistry>,
) -> Result<ArtifactRegistry, MaterializationError> {
    let Some(disk) = disk else {
        return Ok(checkpoint.clone());
    };
    let conflict = || MaterializationError::new(REGISTRY_PATH, "Artifact registry conflict");
    let checkpoint_covers_disk = registry_covers(checkpoint, &disk);
    let disk_covers_checkpoint = registry_covers(&disk, checkpoint);
    let same_history = disk.information_log_uuid == checkpoint.information_log_uuid;
    if checkpoint_covers_disk && same_history {
        return Ok(checkpoint.clone());
    }
    if disk_covers_checkpoint && checkpoint.artifacts.is_empty() {
        return Err(conflict());
    }
    if disk_covers_checkpoint && !checkpoint_covers_disk && same_history {
        if disk_only_adds_independent_documents(&disk, checkpoint) {
            return merge_registries(&disk, checkpoint);
        }
        return Err(conflict());
    }
    if checkpoint_covers_disk || disk_covers_checkpoint || !same_history {
        return merge_registries(&disk, checkpoint);
    }
    Err(conflict())
}

fn host_lock_path(cx: &BackendCx) -> Option<PathBuf> {
    let workspace = cx.state.get("workspace_path")?.as_str()?;
    let root = Path::new(workspace);
    root.exists()
        .then(|| root.join("plan").join(".artifact-registry.lock"))
}

pub(super) fn acquire_host_lock(path: &Path) -> Result<std::fs::File, MaterializationError> {
    let unavailable = |error: std::io::Error| {
        MaterializationError::new(
            REGISTRY_PATH,
            format!("Workspace lock unavailable: {error}"),
        )
    };
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(unavailable)?;
    }
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(unavailable)?;
    file.lock().map_err(unavailable)?;
    Ok(file)
}

/// Write snapshots, views, then the publication envelope. Never claim atomic CAS.
pub async fn materialize(
    registry: &ArtifactRegistry,
    backend: &BackendRef,
    cx: &mut BackendCx,
) -> Result<ArtifactRegistry, MaterializationError> {
    let _guard = PUBLICATION_LOCK.lock().await;
    let _lock_file = match host_lock_path(cx) {
        Some(path) => Some(acquire_host_lock(&path)?),
        None => None,
    };
    let conflict = || MaterializationError::new(REGISTRY_PATH, "Artifact registry conflict");
    for _ in 0..8 {
        let disk = load_registry(registry, backend, cx).await?;
        let target = reconcile_registry(registry, disk.clone())?;
        let published = publish(&target, backend, cx, disk.as_ref()).await?;
        let changed = disk.as_ref() != Some(&published);
        if changed {
            commit_registry(backend, cx, dump_indent2(&published)?).await?;
        }
        if let Some(after) = load_registry(&published, backend, cx).await?
            && registry_covers(&after, &published)
        {
            // Also finish an interrupted acknowledgement on an unchanged retry.
            if after == published
                && prepared(backend, cx, &intent(&dump_indent2(&published)?)).await?
            {
                upload(backend, cx, PENDING, b"done".to_vec()).await?;
            }
            return Ok(after);
        }
    }
    Err(conflict())
}

fn require_unique_publication_paths(
    registry: &ArtifactRegistry,
) -> Result<(), MaterializationError> {
    let mut claimed = std::collections::HashMap::new();
    for artifact in registry.artifacts.values() {
        if artifact.revisions.is_empty() || artifact.draft.kind == ArtifactKind::InfoEntry {
            continue;
        }
        let owner = artifact.document_uuid.to_string();
        let current = artifact
            .revisions
            .last()
            .expect("checked revisions")
            .relative_path
            .as_str();
        for path in std::iter::once(current).chain(artifact.aliases.iter().map(String::as_str)) {
            if let Some(previous) = claimed.get(path)
                && previous != &owner
            {
                return Err(MaterializationError::new(
                    REGISTRY_PATH,
                    "Artifact registry conflict",
                ));
            }
            claimed.insert(path.to_string(), owner.clone());
        }
    }
    Ok(())
}

async fn publish(
    registry: &ArtifactRegistry,
    backend: &BackendRef,
    cx: &mut BackendCx,
    disk: Option<&ArtifactRegistry>,
) -> Result<ArtifactRegistry, MaterializationError> {
    let confirmed: std::collections::HashSet<_> = disk
        .into_iter()
        .flat_map(checkpoint_publication_paths)
        .collect();
    require_unique_publication_paths(registry)?;
    for artifact in registry.artifacts.values() {
        for revision in &artifact.revisions {
            let path = format!(
                "plan/artifacts/{}/{:06}.json",
                artifact.document_uuid, revision.revision
            );
            snapshot(
                confirmed.contains(&path),
                backend,
                cx,
                &path,
                dump_indent2(revision)?,
            )
            .await?;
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
        snapshot(
            confirmed.contains(&path),
            backend,
            cx,
            &path,
            dump_indent2(projection)?,
        )
        .await?;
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
    Ok(result)
}

pub fn pending_files(cx: &BackendCx) -> Option<Value> {
    (!cx.pending.is_empty()).then(|| Value::Object(cx.pending.clone()))
}
