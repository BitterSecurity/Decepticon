use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{Result, WorkStoreError};
use crate::artifact::{ArtifactKind, ArtifactRegistry, sha256_hex};
use crate::sandbox::work::WorkToolScope;

pub const MAX_EVIDENCE_BYTES: usize = 1024 * 1024;
const MAX_REFERENCES: usize = 100;

#[derive(Clone, Debug)]
pub struct CapturedEvidence {
    pub finding_id: String,
    pub revision: u64,
    pub finding_hash: String,
    pub path: String,
    pub sha256: String,
    pub bytes: Vec<u8>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EvidenceDetail {
    pub id: String,
    pub finding_id: String,
    pub revision: u64,
    pub path: String,
    pub sha256: String,
    pub text: Option<String>,
    pub data_b64: Option<String>,
}

fn canonical_path(value: &Value) -> Result<String> {
    let path = value
        .as_str()
        .ok_or(WorkStoreError::InvalidInput("evidence path is not text"))?;
    if path.is_empty()
        || path.len() > 1024
        || ![
            "findings/evidence/",
            "recon/evidence/",
            "exploit/evidence/",
            "evidence/",
        ]
        .iter()
        .any(|root| path.starts_with(root))
        || path
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
        || path.bytes().any(|byte| b"\\?#%:".contains(&byte))
        || path
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Err(WorkStoreError::InvalidInput("invalid evidence path"));
    }
    Ok(path.into())
}

pub(super) fn references(metadata: &indexmap::IndexMap<String, Value>) -> Result<BTreeSet<String>> {
    let mut paths = BTreeSet::new();
    if let Some(pointer) = metadata.get("evidence_pointer") {
        paths.insert(canonical_path(pointer)?);
    }
    if let Some(manifest) = metadata.get("evidence_manifest") {
        let items = manifest
            .as_array()
            .ok_or(WorkStoreError::InvalidInput("invalid evidence manifest"))?;
        if items.len() > MAX_REFERENCES {
            return Err(WorkStoreError::InvalidInput("too many evidence references"));
        }
        for item in items {
            paths
                .insert(canonical_path(item.get("path").ok_or(
                    WorkStoreError::InvalidInput("missing evidence path"),
                )?)?);
        }
    }
    if let Some(steps) = metadata.get("attack_steps") {
        let items = steps
            .as_array()
            .ok_or(WorkStoreError::InvalidInput("invalid attack steps"))?;
        if items.len() > 30 {
            return Err(WorkStoreError::InvalidInput("too many attack steps"));
        }
        for step in items {
            if let Some(text) = step.as_str() {
                if text.trim().is_empty() || text.len() > 2000 {
                    return Err(WorkStoreError::InvalidInput("invalid attack step"));
                }
                continue;
            }
            let item = step
                .as_object()
                .ok_or(WorkStoreError::InvalidInput("invalid attack step"))?;
            if !item
                .get("label")
                .and_then(Value::as_str)
                .is_some_and(|value| !value.trim().is_empty() && value.len() <= 2000)
                || !matches!(
                    item.get("status").and_then(Value::as_str),
                    Some("observed" | "untested")
                )
            {
                return Err(WorkStoreError::InvalidInput("invalid attack step"));
            }
            if let Some(refs) = item.get("evidence_refs") {
                let refs = refs
                    .as_array()
                    .ok_or(WorkStoreError::InvalidInput("invalid step evidence"))?;
                if refs.len() > MAX_REFERENCES {
                    return Err(WorkStoreError::InvalidInput("too many step references"));
                }
                for reference in refs {
                    paths.insert(canonical_path(reference)?);
                }
            }
        }
    }
    if paths.len() > MAX_REFERENCES {
        return Err(WorkStoreError::InvalidInput("too many evidence references"));
    }
    Ok(paths)
}

pub async fn capture(
    registry: &ArtifactRegistry,
    scope: &WorkToolScope,
) -> Result<Vec<CapturedEvidence>> {
    super::artifact_revision::final_revisions(registry)?;
    let daemon = scope
        .daemon_for_workspace(WorkToolScope::GRAPH_WORKSPACE)
        .map_err(WorkStoreError::Checkpoint)?;
    let mut captures = Vec::new();
    let mut total_bytes = 0usize;
    for artifact in registry
        .artifacts
        .values()
        .filter(|artifact| artifact.draft.kind == ArtifactKind::Finding)
    {
        let Some(revision) = artifact.revisions.last() else {
            continue;
        };
        for path in references(&revision.draft.metadata)? {
            let bytes = daemon
                .read_evidence(&path)
                .await
                .map_err(WorkStoreError::Checkpoint)?;
            if bytes.len() > MAX_EVIDENCE_BYTES {
                return Err(WorkStoreError::InvalidInput("evidence too large"));
            }
            total_bytes = total_bytes
                .checked_add(bytes.len())
                .ok_or(WorkStoreError::InvalidInput("evidence total too large"))?;
            if total_bytes > 8 * 1024 * 1024 {
                return Err(WorkStoreError::InvalidInput("evidence total too large"));
            }
            captures.push(CapturedEvidence {
                finding_id: artifact.document_uuid.to_string(),
                revision: revision.revision,
                finding_hash: revision.content_hash.clone(),
                path,
                sha256: sha256_hex(&bytes),
                bytes,
            });
        }
    }
    Ok(captures)
}

impl super::WorkStore {
    pub async fn evidence_detail(
        &self,
        work_id: &super::WorkId,
        sequence: i64,
    ) -> Result<Option<EvidenceDetail>> {
        use base64::{Engine, engine::general_purpose::STANDARD};
        use sqlx::Row;
        if sequence <= 0 {
            return Err(WorkStoreError::InvalidInput("invalid evidence sequence"));
        }
        let row = sqlx::query("SELECT e.payload, v.intent_id, v.generation, v.finding_id, v.revision, v.finding_hash, v.path, v.sha256, v.content FROM work_evidence v JOIN work_run_events e ON e.sequence = v.event_sequence JOIN work_run_intents i ON i.id = e.intent_id WHERE v.event_sequence = ? AND v.work_id = ? AND i.work_id = ? AND i.state = 'ended' AND i.run_generation = e.generation AND v.generation = e.generation AND v.intent_id = e.intent_id AND e.kind = 'evidence'")
            .bind(sequence).bind(work_id.as_str()).bind(work_id.as_str()).fetch_optional(&self.pool).await?;
        let Some(row) = row else { return Ok(None) };
        let payload: String = row.try_get("payload")?;
        let event: super::WorkRunEventData =
            serde_json::from_str(&payload).map_err(|_| WorkStoreError::NeedsAttention)?;
        let id: String = row.try_get("sha256")?;
        let finding_id: String = row.try_get("finding_id")?;
        let path: String = row.try_get("path")?;
        let revision: i64 = row.try_get("revision")?;
        let finding_hash: String = row.try_get("finding_hash")?;
        let bytes: Vec<u8> = row.try_get("content")?;
        if bytes.len() > MAX_EVIDENCE_BYTES
            || sha256_hex(&bytes) != id
            || revision <= 0
            || !matches!(event, super::WorkRunEventData::Evidence { id: ref event_id, label: ref event_path, finding_id: Some(ref event_finding), revision: Some(event_revision) }
                if event_id == &id && event_path == &path && event_finding == &finding_id && event_revision == revision as u64)
        {
            return Err(WorkStoreError::NeedsAttention);
        }
        let revision_row = sqlx::query("SELECT content_hash, revision_json, revision_hash FROM work_artifact_revisions WHERE work_id = ? AND document_uuid = ? AND revision = ?")
            .bind(work_id.as_str()).bind(&finding_id).bind(revision).fetch_optional(&self.pool).await?.ok_or(WorkStoreError::NeedsAttention)?;
        if revision_row.try_get::<String, _>("content_hash")? != finding_hash {
            return Err(WorkStoreError::NeedsAttention);
        }
        let saved = super::artifact_revision::decode_saved_revision(
            &revision_row.try_get::<Vec<u8>, _>("revision_json")?,
            &revision_row.try_get::<String, _>("revision_hash")?,
            &finding_hash,
            uuid::Uuid::parse_str(&finding_id).map_err(|_| WorkStoreError::NeedsAttention)?,
            revision as u64,
        )?;
        if saved.kind != ArtifactKind::Finding
            || !references(&saved.revision.draft.metadata)?.contains(&path)
        {
            return Err(WorkStoreError::NeedsAttention);
        }
        let text = std::str::from_utf8(&bytes)
            .ok()
            .filter(|value| !value.contains('\0'))
            .map(str::to_owned);
        let data_b64 = if text.is_some() {
            None
        } else {
            Some(STANDARD.encode(&bytes))
        };
        Ok(Some(EvidenceDetail {
            id,
            finding_id,
            revision: revision as u64,
            path,
            sha256: sha256_hex(&bytes),
            text,
            data_b64,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_canonical_evidence_paths_are_captured() {
        assert_eq!(
            canonical_path(&json!("findings/evidence/proof.txt")).unwrap(),
            "findings/evidence/proof.txt"
        );
        for path in [
            "/workspace/findings/evidence/proof.txt",
            "findings/evidence/../proof.txt",
            "findings/evidence/link%2ftarget",
            "plan/roe.json",
            "evidence//proof",
            "evidence/proof?raw",
        ] {
            assert!(canonical_path(&json!(path)).is_err(), "{path}");
        }
    }

    #[test]
    fn malformed_reference_is_not_silently_ignored() {
        let mut metadata = indexmap::IndexMap::new();
        metadata.insert(
            "evidence_manifest".into(),
            json!([{"path":"evidence/ok.txt"}, {"path":"../secret"}]),
        );
        assert!(references(&metadata).is_err());
        metadata.clear();
        metadata.insert("attack_steps".into(), json!([42]));
        assert!(references(&metadata).is_err());
        metadata.insert("attack_steps".into(), json!([{"status":"observed"}]));
        assert!(references(&metadata).is_err());
    }
}
