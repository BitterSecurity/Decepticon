use chrono::Utc;
use serde::{Deserialize, Serialize};
use sqlx::Row;
use uuid::Uuid;

use super::{ClaimedWorkRun, Result, WorkId, WorkRunEventData, WorkStore, WorkStoreError};
use crate::artifact::{
    Artifact, ArtifactKind, ArtifactRegistry, ArtifactRevision, canonical_content, render_artifact,
    sha256_hex,
};

const MAX_REVISION_BYTES: usize = 1024 * 1024;
pub(super) const MAX_REGISTRY_BYTES: usize = 8 * 1024 * 1024;

pub(super) fn final_revisions(registry: &ArtifactRegistry) -> Result<Vec<PendingArtifactRevision>> {
    registry
        .validate()
        .map_err(|_| WorkStoreError::InvalidInput("invalid artifact registry"))?;
    if !registry.materialized
        && registry
            .artifacts
            .values()
            .any(|item| !item.revisions.is_empty())
    {
        return Err(WorkStoreError::InvalidInput(
            "artifact publication is pending",
        ));
    }
    let mut result = Vec::new();
    for (key, artifact) in &registry.artifacts {
        if key != &artifact.document_uuid.to_string()
            || artifact
                .revisions
                .last()
                .is_some_and(|last| last.draft != artifact.draft)
        {
            return Err(WorkStoreError::InvalidInput(
                "inconsistent artifact identity",
            ));
        }
        let mut previous = None;
        for (index, revision) in artifact.revisions.iter().enumerate() {
            if revision.revision != index as u64 + 1 || revision.previous_hash != previous {
                return Err(WorkStoreError::InvalidInput(
                    "inconsistent artifact history",
                ));
            }
            let historical = Artifact {
                draft: revision.draft.clone(),
                revisions: artifact.revisions[..=index].to_vec(),
                ..artifact.clone()
            };
            let (_, encoded) = validated_revision(&historical)?;
            if encoded.len() > MAX_REVISION_BYTES {
                return Err(WorkStoreError::InvalidInput(
                    "artifact revision is too large",
                ));
            }
            result.push(
                serde_json::from_slice(&encoded)
                    .map_err(|_| WorkStoreError::InvalidInput("invalid artifact revision"))?,
            );
            previous = Some(revision.content_hash.clone());
        }
    }
    Ok(result)
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct PendingArtifactRevision {
    pub label: String,
    pub number: u64,
    pub kind: ArtifactKind,
    pub revision: ArtifactRevision,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct FindingDetail {
    pub id: String,
    pub revision: u64,
    pub label: String,
    pub title: String,
    pub severity: String,
    pub markdown: String,
    pub content_hash: String,
}

pub(super) fn decode_saved_revision(
    bytes: &[u8],
    revision_hash: &str,
    content_hash: &str,
    document: Uuid,
    revision: u64,
) -> Result<PendingArtifactRevision> {
    if bytes.len() > MAX_REVISION_BYTES || sha256_hex(bytes) != revision_hash {
        return Err(WorkStoreError::NeedsAttention);
    }
    let saved: PendingArtifactRevision =
        serde_json::from_slice(bytes).map_err(|_| WorkStoreError::NeedsAttention)?;
    if saved.revision.document_uuid != document
        || saved.revision.revision != revision
        || saved.revision.content_hash != content_hash
        || saved.kind != saved.revision.draft.kind
    {
        return Err(WorkStoreError::NeedsAttention);
    }
    let artifact = Artifact {
        document_uuid: document,
        label: saved.label.clone(),
        number: saved.number,
        draft: saved.revision.draft.clone(),
        draft_version: 1,
        revisions: Vec::new(),
        aliases: Vec::new(),
    };
    validate_content(&artifact, &saved.revision).map_err(|_| WorkStoreError::NeedsAttention)?;
    Ok(saved)
}

fn validate_content(artifact: &Artifact, revision: &ArtifactRevision) -> Result<()> {
    artifact
        .draft
        .validate()
        .map_err(|_| WorkStoreError::InvalidInput("invalid artifact draft"))?;
    revision
        .author
        .validate()
        .map_err(|_| WorkStoreError::InvalidInput("invalid artifact author"))?;
    if artifact.document_uuid != revision.document_uuid
        || artifact.number == 0
        || artifact.draft.kind != revision.draft.kind
        || revision.revision == 0
        || revision.schema_version != 2
        || revision.reason.trim().is_empty()
        || revision.draft != artifact.draft
        || revision.relative_path
            != artifact
                .current_path()
                .map_err(|_| WorkStoreError::InvalidInput("invalid artifact path"))?
    {
        return Err(WorkStoreError::InvalidInput(
            "inconsistent artifact revision",
        ));
    }
    let content = canonical_content(&artifact.draft)
        .map_err(|_| WorkStoreError::InvalidInput("invalid artifact draft"))?;
    if sha256_hex(&content) != revision.content_hash
        || render_artifact(artifact, revision.revision, &revision.content_hash)
            .map_err(|_| WorkStoreError::InvalidInput("invalid artifact render"))?
            != revision.markdown
        || sha256_hex(revision.markdown.as_bytes()) != revision.markdown_sha256
    {
        return Err(WorkStoreError::InvalidInput("artifact content mismatch"));
    }
    Ok(())
}

fn validated_revision(artifact: &Artifact) -> Result<(&ArtifactRevision, Vec<u8>)> {
    let revision = artifact
        .revisions
        .last()
        .ok_or(WorkStoreError::InvalidInput("missing artifact revision"))?;
    if revision.revision != artifact.revision() {
        return Err(WorkStoreError::InvalidInput(
            "inconsistent artifact revision",
        ));
    }
    validate_content(artifact, revision)?;
    let encoded = serde_json::to_vec(&PendingArtifactRevision {
        label: artifact.label.clone(),
        number: artifact.number,
        kind: artifact.draft.kind,
        revision: revision.clone(),
    })
    .map_err(|_| WorkStoreError::InvalidInput("invalid artifact revision"))?;
    if encoded.len() > MAX_REVISION_BYTES {
        return Err(WorkStoreError::InvalidInput(
            "artifact revision is too large",
        ));
    }
    Ok((revision, encoded))
}

impl WorkStore {
    /// Save an immutable pending copy under the claimed work run. No workspace file is written.
    pub async fn prepare_artifact_revision(
        &self,
        claim: &ClaimedWorkRun,
        artifact: &Artifact,
    ) -> Result<()> {
        let (revision, encoded) = validated_revision(artifact)?;
        let number = i64::try_from(revision.revision)
            .map_err(|_| WorkStoreError::InvalidInput("revision exceeds storage range"))?;
        let document = revision.document_uuid.to_string();
        let mut tx = self.pool.begin().await?;
        let binding: Option<i64> = sqlx::query_scalar("SELECT 1 FROM work_run_intents WHERE id = ? AND work_id = ? AND run_generation = ? AND state = 'claimed'")
            .bind(&claim.intent.id).bind(claim.intent.work_id.as_str()).bind(&claim.generation)
            .fetch_optional(&mut *tx).await?;
        if binding.is_none() {
            return Err(WorkStoreError::NeedsAttention);
        }
        let prior = sqlx::query("SELECT revision, content_hash, revision_json FROM work_artifact_revisions WHERE work_id = ? AND document_uuid = ? ORDER BY revision DESC LIMIT 1")
            .bind(claim.intent.work_id.as_str()).bind(&document).fetch_optional(&mut *tx).await?;
        if let Some(row) = &prior {
            let saved: PendingArtifactRevision =
                serde_json::from_slice(&row.get::<Vec<u8>, _>("revision_json"))
                    .map_err(|_| WorkStoreError::NeedsAttention)?;
            if saved.label != artifact.label
                || saved.number != artifact.number
                || saved.kind != artifact.draft.kind
            {
                return Err(WorkStoreError::RequestConflict);
            }
        }
        let expected = prior.as_ref().map_or(Ok(1), |row| {
            row.get::<i64, _>("revision")
                .checked_add(1)
                .ok_or(WorkStoreError::NeedsAttention)
        })?;
        if number == expected {
            let prior_hash = prior
                .as_ref()
                .map(|row| row.get::<String, _>("content_hash"));
            if revision.previous_hash.as_ref() != prior_hash.as_ref() {
                return Err(WorkStoreError::RequestConflict);
            }
            sqlx::query("INSERT INTO work_artifact_revisions (work_id, document_uuid, revision, intent_id, generation, content_hash, revision_hash, revision_json, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)")
                .bind(claim.intent.work_id.as_str()).bind(&document).bind(number).bind(&claim.intent.id)
                .bind(&claim.generation).bind(&revision.content_hash).bind(sha256_hex(&encoded))
                .bind(&encoded).bind(Utc::now().to_rfc3339()).execute(&mut *tx).await?;
        } else {
            let row = sqlx::query("SELECT intent_id, generation, revision_json FROM work_artifact_revisions WHERE work_id = ? AND document_uuid = ? AND revision = ?")
                .bind(claim.intent.work_id.as_str()).bind(&document).bind(number).fetch_optional(&mut *tx).await?;
            let Some(row) = row else {
                return Err(WorkStoreError::RequestConflict);
            };
            if row.get::<String, _>("intent_id") != claim.intent.id
                || row.get::<String, _>("generation") != claim.generation
                || row.get::<Vec<u8>, _>("revision_json") != encoded
            {
                return Err(WorkStoreError::RequestConflict);
            }
        }
        tx.commit().await?;
        Ok(())
    }

    /// Retrieve a pending copy for a trusted publication retry; verify protected bytes first.
    pub async fn pending_artifact_revision(
        &self,
        claim: &ClaimedWorkRun,
        document: Uuid,
        revision: u64,
    ) -> Result<Option<PendingArtifactRevision>> {
        let number = i64::try_from(revision)
            .map_err(|_| WorkStoreError::InvalidInput("revision exceeds storage range"))?;
        let row = sqlx::query("SELECT revision_json, revision_hash, content_hash FROM work_artifact_revisions WHERE work_id = ? AND document_uuid = ? AND revision = ? AND intent_id = ? AND generation = ?")
            .bind(claim.intent.work_id.as_str()).bind(document.to_string()).bind(number)
            .bind(&claim.intent.id).bind(&claim.generation).fetch_optional(&self.pool).await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let bytes: Vec<u8> = row.try_get("revision_json")?;
        Ok(Some(decode_saved_revision(
            &bytes,
            &row.try_get::<String, _>("revision_hash")?,
            &row.try_get::<String, _>("content_hash")?,
            document,
            revision,
        )?))
    }

    /// Read only the immutable revision named by a finding event in this ended work.
    pub async fn finding_detail(
        &self,
        work_id: &WorkId,
        event_sequence: i64,
    ) -> Result<Option<FindingDetail>> {
        if event_sequence <= 0 {
            return Err(WorkStoreError::InvalidInput(
                "invalid finding event sequence",
            ));
        }
        let event = sqlx::query("SELECT e.payload FROM work_run_events e JOIN work_run_intents i ON i.id = e.intent_id WHERE e.sequence = ? AND i.work_id = ? AND i.state = 'ended' AND e.generation = i.run_generation AND e.kind = 'finding'")
            .bind(event_sequence).bind(work_id.as_str()).fetch_optional(&self.pool).await?;
        let Some(event) = event else { return Ok(None) };
        let payload: String = event.try_get("payload")?;
        let event: WorkRunEventData =
            serde_json::from_str(&payload).map_err(|_| WorkStoreError::NeedsAttention)?;
        let (id, title, severity, revision) = match event {
            WorkRunEventData::Finding { revision: None, .. } => return Ok(None),
            WorkRunEventData::Finding {
                id,
                title,
                severity,
                revision: Some(revision),
            } => (id, title, severity, revision),
            _ => return Err(WorkStoreError::NeedsAttention),
        };
        let document = Uuid::parse_str(&id).map_err(|_| WorkStoreError::NeedsAttention)?;
        if document.to_string() != id || revision == 0 {
            return Err(WorkStoreError::NeedsAttention);
        }
        let number = i64::try_from(revision).map_err(|_| WorkStoreError::NeedsAttention)?;
        let row = sqlx::query("SELECT revision_json, revision_hash, content_hash FROM work_artifact_revisions WHERE work_id = ? AND document_uuid = ? AND revision = ?")
            .bind(work_id.as_str()).bind(&id).bind(number).fetch_optional(&self.pool).await?
            .ok_or(WorkStoreError::NeedsAttention)?;
        let bytes: Vec<u8> = row.try_get("revision_json")?;
        let saved = decode_saved_revision(
            &bytes,
            &row.try_get::<String, _>("revision_hash")?,
            &row.try_get::<String, _>("content_hash")?,
            document,
            revision,
        )?;
        let draft = &saved.revision.draft;
        if saved.kind != ArtifactKind::Finding
            || draft.title != title
            || draft.severity.map(|value| value.as_str()) != Some(severity.as_str())
        {
            return Err(WorkStoreError::NeedsAttention);
        }
        Ok(Some(FindingDetail {
            id,
            revision,
            label: saved.label,
            title,
            severity,
            markdown: saved.revision.markdown,
            content_hash: saved.revision.content_hash,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::artifact::ArtifactRegistry;
    use crate::work_store::{WorkRunIntent, WorkRunIntentState};

    #[tokio::test]
    async fn pending_copy_requires_exact_claim_and_equal_retry() {
        let home = tempfile::tempdir().unwrap();
        let store = WorkStore::open(home.path()).await.unwrap();
        let work = store
            .create_from_first_message("artifact-work", "Assess example.test")
            .await
            .unwrap();
        let other = store
            .create_from_first_message("artifact-other", "Assess other.test")
            .await
            .unwrap();
        let candidate = Uuid::new_v4().to_string();
        let intent = Uuid::new_v4().to_string();
        let generation = Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO roe_candidates (id, work_id, version, document, sha256, policy_sha256, created_at, context_turn_sequence) VALUES (?, ?, 1, ?, 'roe', 'policy', '2026-12-16T00:00:00Z', 1)")
            .bind(&candidate).bind(work.id.as_str()).bind(b"fixture".as_slice()).execute(&store.pool).await.unwrap();
        sqlx::query("INSERT INTO work_run_intents (id, work_id, client_request_id, candidate_id, roe_sha256, policy_sha256, context_turn_sequence, created_at, state, run_generation, claimed_at) VALUES (?, ?, 'artifact-run', ?, 'roe', 'policy', 1, '2026-12-16T00:00:00Z', 'claimed', ?, '2026-12-16T00:00:00Z')")
            .bind(&intent).bind(work.id.as_str()).bind(&candidate).bind(&generation).execute(&store.pool).await.unwrap();
        let claim = ClaimedWorkRun {
            intent: WorkRunIntent {
                id: intent.clone(),
                work_id: work.id.clone(),
                client_request_id: "artifact-run".into(),
                candidate_id: candidate,
                roe_sha256: "roe".into(),
                policy_sha256: "policy".into(),
                context_turn_sequence: 1,
                created_at: "2026-12-16T00:00:00Z".into(),
                state: WorkRunIntentState::Claimed,
            },
            generation,
        };
        let cases: serde_json::Value =
            serde_json::from_str(include_str!("../../fixtures/artifact_registry_cases.json"))
                .unwrap();
        let registry: ArtifactRegistry =
            serde_json::from_value(cases["committed_registry"].clone()).unwrap();
        let artifact = registry.artifacts.values().next().unwrap().clone();
        let revision = artifact.revisions.last().unwrap();
        store
            .prepare_artifact_revision(&claim, &artifact)
            .await
            .unwrap();
        store
            .prepare_artifact_revision(&claim, &artifact)
            .await
            .unwrap();
        assert_eq!(
            store
                .pending_artifact_revision(&claim, artifact.document_uuid, revision.revision)
                .await
                .unwrap()
                .unwrap(),
            PendingArtifactRevision {
                label: artifact.label.clone(),
                number: artifact.number,
                kind: artifact.draft.kind,
                revision: revision.clone()
            }
        );
        let mut wrong = claim.clone();
        wrong.intent.work_id = other.id;
        assert!(
            store
                .pending_artifact_revision(&wrong, artifact.document_uuid, revision.revision)
                .await
                .unwrap()
                .is_none()
        );
        assert!(matches!(
            store.prepare_artifact_revision(&wrong, &artifact).await,
            Err(WorkStoreError::NeedsAttention)
        ));
        let mut changed = artifact.clone();
        changed
            .revisions
            .last_mut()
            .unwrap()
            .reason
            .push_str(" changed");
        assert!(matches!(
            store.prepare_artifact_revision(&claim, &changed).await,
            Err(WorkStoreError::RequestConflict)
        ));
        let mut empty_reason = artifact.clone();
        empty_reason.revisions.last_mut().unwrap().reason = "  ".into();
        assert!(matches!(
            store.prepare_artifact_revision(&claim, &empty_reason).await,
            Err(WorkStoreError::InvalidInput(_))
        ));
        let mut changed_identity = artifact.clone();
        changed_identity.label.push_str("-other");
        let changed_markdown =
            render_artifact(&changed_identity, revision.revision, &revision.content_hash).unwrap();
        let changed_revision = changed_identity.revisions.last_mut().unwrap();
        changed_revision.markdown = changed_markdown;
        changed_revision.markdown_sha256 = sha256_hex(changed_revision.markdown.as_bytes());
        assert!(matches!(
            store
                .prepare_artifact_revision(&claim, &changed_identity)
                .await,
            Err(WorkStoreError::RequestConflict)
        ));
        let mut new_artifact = artifact.clone();
        let mut next = revision.clone();
        next.revision += 1;
        next.previous_hash = Some(revision.content_hash.clone());
        next.markdown = render_artifact(&new_artifact, next.revision, &next.content_hash).unwrap();
        next.markdown_sha256 = sha256_hex(next.markdown.as_bytes());
        new_artifact.revisions.push(next);
        let mut drift = new_artifact.clone();
        drift.number += 1;
        let drift_path = drift.current_path().unwrap();
        let drift_markdown = render_artifact(&drift, 2, &revision.content_hash).unwrap();
        let drift_revision = drift.revisions.last_mut().unwrap();
        drift_revision.relative_path = drift_path;
        drift_revision.markdown = drift_markdown;
        drift_revision.markdown_sha256 = sha256_hex(drift_revision.markdown.as_bytes());
        assert!(matches!(
            store.prepare_artifact_revision(&claim, &drift).await,
            Err(WorkStoreError::RequestConflict)
        ));
        sqlx::query("UPDATE work_run_intents SET state = 'ended' WHERE id = ?")
            .bind(&intent)
            .execute(&store.pool)
            .await
            .unwrap();
        assert!(matches!(
            store.prepare_artifact_revision(&claim, &new_artifact).await,
            Err(WorkStoreError::NeedsAttention)
        ));
        let saved_bytes: Vec<u8> = sqlx::query_scalar(
            "SELECT revision_json FROM work_artifact_revisions WHERE work_id = ?",
        )
        .bind(work.id.as_str())
        .fetch_one(&store.pool)
        .await
        .unwrap();
        let mut invalid_saved: PendingArtifactRevision =
            serde_json::from_slice(&saved_bytes).unwrap();
        invalid_saved.revision.markdown.push_str("tampered");
        let invalid_bytes = serde_json::to_vec(&invalid_saved).unwrap();
        sqlx::query("UPDATE work_artifact_revisions SET revision_json = ?, revision_hash = ? WHERE work_id = ?")
            .bind(&invalid_bytes).bind(sha256_hex(&invalid_bytes)).bind(work.id.as_str())
            .execute(&store.pool).await.unwrap();
        assert!(matches!(
            store
                .pending_artifact_revision(&claim, artifact.document_uuid, revision.revision)
                .await,
            Err(WorkStoreError::NeedsAttention)
        ));
        sqlx::query("UPDATE work_artifact_revisions SET revision_json = ? WHERE work_id = ?")
            .bind(b"tampered".as_slice())
            .bind(work.id.as_str())
            .execute(&store.pool)
            .await
            .unwrap();
        assert!(matches!(
            store
                .pending_artifact_revision(&claim, artifact.document_uuid, revision.revision)
                .await,
            Err(WorkStoreError::NeedsAttention)
        ));
    }
}
