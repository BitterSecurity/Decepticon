use super::artifact_revision::final_revisions;
use super::evidence::CapturedEvidence;
use crate::artifact::{ArtifactKind, ArtifactRegistry, sha256_hex};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sqlx::Row;

use super::{ClaimedWorkRun, Result, WorkId, WorkStore, WorkStoreError};

const MAX_EVENT_BYTES: usize = 256 * 1024;
const MAX_PAGE: u32 = 100;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpecialistPhase {
    Started,
    Ended,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WorkRunEventData {
    Assistant {
        role: String,
        text: String,
    },
    Progress {
        role: String,
        summary: String,
    },
    Specialist {
        agent: String,
        session_id: String,
        phase: SpecialistPhase,
    },
    Finding {
        id: String,
        title: String,
        severity: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        revision: Option<u64>,
    },
    Evidence {
        id: String,
        label: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        finding_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        revision: Option<u64>,
    },
    BrowserFrame {
        sha256: String,
        bytes: u64,
    },
    Status {
        state: String,
    },
}

impl WorkRunEventData {
    fn kind(&self) -> &'static str {
        match self {
            Self::Assistant { .. } => "assistant",
            Self::Progress { .. } => "progress",
            Self::Specialist { .. } => "specialist",
            Self::Finding { .. } => "finding",
            Self::Evidence { .. } => "evidence",
            Self::BrowserFrame { .. } => "browser_frame",
            Self::Status { .. } => "status",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkRunEvent {
    pub sequence: i64,
    pub work_id: WorkId,
    pub intent_id: String,
    pub generation: String,
    pub data: WorkRunEventData,
    pub created_at: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkRunSnapshot {
    pub intent_id: String,
    pub client_request_id: String,
    pub generation: Option<String>,
    pub state: String,
}

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize)]
pub struct WorkRunHistoryEntry {
    pub sequence: i64,
    pub intent_id: String,
    pub client_request_id: String,
    pub generation: Option<String>,
    pub state: String,
    pub created_at: String,
}

fn decode_run_snapshot(row: sqlx::sqlite::SqliteRow) -> Result<WorkRunSnapshot> {
    let state: String = row.try_get("state")?;
    if !matches!(
        state.as_str(),
        "pending" | "claimed" | "needs_attention" | "ended"
    ) {
        return Err(WorkStoreError::InvalidStoredState(
            "invalid run state".into(),
        ));
    }
    Ok(WorkRunSnapshot {
        intent_id: row.try_get("id")?,
        client_request_id: row.try_get("client_request_id")?,
        generation: row.try_get("run_generation")?,
        state,
    })
}

impl WorkStore {
    pub(crate) async fn finish_claim_success(&self, claim: &ClaimedWorkRun) -> Result<i64> {
        self.finish_claim_success_with_artifacts(claim, &ArtifactRegistry::default())
            .await
    }

    pub(crate) async fn finish_claim_success_with_artifacts(
        &self,
        claim: &ClaimedWorkRun,
        registry: &ArtifactRegistry,
    ) -> Result<i64> {
        if claim.generation.is_empty() {
            return Err(WorkStoreError::InvalidInput("run generation is missing"));
        }
        self.finish_claim_success_with_evidence(claim, registry, &[])
            .await
    }

    pub(crate) async fn finish_claim_success_with_evidence(
        &self,
        claim: &ClaimedWorkRun,
        registry: &ArtifactRegistry,
        captures: &[CapturedEvidence],
    ) -> Result<i64> {
        if claim.generation.is_empty() {
            return Err(WorkStoreError::InvalidInput("run generation is missing"));
        }
        let revisions = final_revisions(registry)?;
        let mut tx = self.pool.begin().await?;
        let changed = sqlx::query("UPDATE work_run_intents SET state = 'ended' WHERE id = ? AND work_id = ? AND run_generation = ? AND state = 'claimed' AND EXISTS (SELECT 1 FROM work_run_invocations WHERE intent_id = work_run_intents.id AND generation = work_run_intents.run_generation)")
            .bind(&claim.intent.id).bind(claim.intent.work_id.as_str()).bind(&claim.generation)
            .execute(&mut *tx).await?.rows_affected();
        if changed != 1 {
            return Err(WorkStoreError::NeedsAttention);
        }
        for saved in &revisions {
            let revision = &saved.revision;
            let number = i64::try_from(revision.revision)
                .map_err(|_| WorkStoreError::InvalidInput("revision exceeds storage range"))?;
            let document = revision.document_uuid.to_string();
            let encoded = serde_json::to_vec(saved)
                .map_err(|_| WorkStoreError::InvalidInput("invalid artifact revision"))?;
            let existing = sqlx::query("SELECT revision_json, revision_hash, content_hash FROM work_artifact_revisions WHERE work_id = ? AND document_uuid = ? AND revision = ?")
                .bind(claim.intent.work_id.as_str()).bind(&document).bind(number).fetch_optional(&mut *tx).await?;
            if let Some(row) = existing {
                if row.get::<Vec<u8>, _>("revision_json") != encoded
                    || row.get::<String, _>("revision_hash") != sha256_hex(&encoded)
                    || row.get::<String, _>("content_hash") != revision.content_hash
                {
                    return Err(WorkStoreError::NeedsAttention);
                }
            } else {
                sqlx::query("INSERT INTO work_artifact_revisions (work_id, document_uuid, revision, intent_id, generation, content_hash, revision_hash, revision_json, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)")
                    .bind(claim.intent.work_id.as_str()).bind(&document).bind(number).bind(&claim.intent.id).bind(&claim.generation)
                    .bind(&revision.content_hash).bind(sha256_hex(&encoded)).bind(&encoded).bind(Utc::now().to_rfc3339())
                    .execute(&mut *tx).await?;
            }
        }
        for capture in captures {
            if capture.bytes.len() > super::evidence::MAX_EVIDENCE_BYTES
                || sha256_hex(&capture.bytes) != capture.sha256
                || !revisions.iter().any(|saved| {
                    saved.kind == ArtifactKind::Finding
                        && saved.revision.document_uuid.to_string() == capture.finding_id
                        && saved.revision.revision == capture.revision
                        && saved.revision.content_hash == capture.finding_hash
                        && super::evidence::references(&saved.revision.draft.metadata)
                            .is_ok_and(|paths| paths.contains(&capture.path))
                })
            {
                return Err(WorkStoreError::InvalidInput("invalid evidence capture"));
            }
            let data = WorkRunEventData::Evidence {
                id: capture.sha256.clone(),
                label: capture.path.clone(),
                finding_id: Some(capture.finding_id.clone()),
                revision: Some(capture.revision),
            };
            let payload = serde_json::to_string(&data)
                .map_err(|_| WorkStoreError::InvalidInput("invalid evidence event"))?;
            let sequence: i64 = sqlx::query_scalar("INSERT INTO work_run_events (intent_id, generation, kind, payload, created_at) VALUES (?, ?, 'evidence', ?, ?) RETURNING sequence")
                .bind(&claim.intent.id).bind(&claim.generation).bind(payload).bind(Utc::now().to_rfc3339())
                .fetch_one(&mut *tx).await?;
            sqlx::query("INSERT INTO work_evidence (event_sequence, work_id, intent_id, generation, finding_id, revision, finding_hash, path, sha256, content) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)")
                .bind(sequence).bind(claim.intent.work_id.as_str()).bind(&claim.intent.id)
                .bind(&claim.generation).bind(&capture.finding_id)
                .bind(i64::try_from(capture.revision).map_err(|_| WorkStoreError::InvalidInput("invalid evidence revision"))?)
                .bind(&capture.finding_hash).bind(&capture.path).bind(&capture.sha256).bind(&capture.bytes)
                .execute(&mut *tx).await?;
        }
        for artifact in registry
            .artifacts
            .values()
            .filter(|item| item.draft.kind == ArtifactKind::Finding && !item.revisions.is_empty())
        {
            let data = WorkRunEventData::Finding {
                id: artifact.document_uuid.to_string(),
                title: artifact.draft.title.clone(),
                severity: artifact
                    .draft
                    .severity
                    .expect("validated finding severity")
                    .as_str()
                    .into(),
                revision: Some(artifact.revision()),
            };
            let payload = serde_json::to_string(&data)
                .map_err(|_| WorkStoreError::InvalidInput("invalid finding event"))?;
            if payload.len() > MAX_EVENT_BYTES {
                return Err(WorkStoreError::InvalidInput("finding event is too large"));
            }
            sqlx::query("INSERT INTO work_run_events (intent_id, generation, kind, payload, created_at) VALUES (?, ?, ?, ?, ?)")
                .bind(&claim.intent.id).bind(&claim.generation).bind(data.kind()).bind(payload).bind(Utc::now().to_rfc3339())
                .execute(&mut *tx).await?;
        }
        let data = WorkRunEventData::Status {
            state: "completed".into(),
        };
        let payload = serde_json::to_string(&data)
            .map_err(|_| WorkStoreError::InvalidInput("run event cannot be encoded"))?;
        let sequence: i64 = sqlx::query_scalar("INSERT INTO work_run_events (intent_id, generation, kind, payload, created_at) VALUES (?, ?, ?, ?, ?) RETURNING sequence")
            .bind(&claim.intent.id).bind(&claim.generation).bind(data.kind()).bind(payload)
            .bind(Utc::now().to_rfc3339()).fetch_one(&mut *tx).await?;
        tx.commit().await?;
        Ok(sequence)
    }

    pub async fn latest_run_snapshot(&self, work_id: &WorkId) -> Result<Option<WorkRunSnapshot>> {
        let row = sqlx::query("SELECT i.id, i.client_request_id, i.run_generation, i.state FROM work_run_order o JOIN work_run_intents i ON i.id = o.intent_id WHERE i.work_id = ? ORDER BY o.sequence DESC LIMIT 1")
            .bind(work_id.as_str()).fetch_optional(&self.pool).await?;
        row.map(decode_run_snapshot).transpose()
    }

    pub async fn run_snapshot(
        &self,
        work_id: &WorkId,
        intent_id: &str,
    ) -> Result<Option<WorkRunSnapshot>> {
        let row = sqlx::query(
            "SELECT id, client_request_id, run_generation, state FROM work_run_intents WHERE work_id = ? AND id = ?",
        )
        .bind(work_id.as_str())
        .bind(intent_id)
        .fetch_optional(&self.pool)
        .await?;
        row.map(decode_run_snapshot).transpose()
    }

    pub async fn run_history(
        &self,
        work_id: &WorkId,
        before_sequence: Option<i64>,
        limit: u32,
    ) -> Result<Vec<WorkRunHistoryEntry>> {
        if limit == 0 || limit > 50 || before_sequence.is_some_and(|value| value <= 0) {
            return Err(WorkStoreError::InvalidInput("invalid run history page"));
        }
        let rows = sqlx::query("SELECT o.sequence, i.id, i.client_request_id, i.run_generation, i.state, i.created_at FROM work_run_order o JOIN work_run_intents i ON i.id = o.intent_id WHERE i.work_id = ? AND o.sequence < ? ORDER BY o.sequence DESC LIMIT ?")
            .bind(work_id.as_str()).bind(before_sequence.unwrap_or(i64::MAX)).bind(i64::from(limit))
            .fetch_all(&self.pool).await?;
        rows.into_iter()
            .map(|row| {
                let sequence = row.try_get("sequence")?;
                let created_at = row.try_get("created_at")?;
                let run = decode_run_snapshot(row)?;
                Ok(WorkRunHistoryEntry {
                    sequence,
                    intent_id: run.intent_id,
                    client_request_id: run.client_request_id,
                    generation: run.generation,
                    state: run.state,
                    created_at,
                })
            })
            .collect()
    }

    pub async fn append_run_event(
        &self,
        claim: &ClaimedWorkRun,
        data: &WorkRunEventData,
    ) -> Result<i64> {
        let payload = serde_json::to_string(data)
            .map_err(|_| WorkStoreError::InvalidInput("run event cannot be encoded"))?;
        if payload.len() > MAX_EVENT_BYTES || claim.generation.is_empty() {
            return Err(WorkStoreError::InvalidInput(
                "run event is too large or unbound",
            ));
        }
        let sequence: Option<i64> = sqlx::query_scalar("INSERT INTO work_run_events (intent_id, generation, kind, payload, created_at) SELECT id, run_generation, ?, ?, ? FROM work_run_intents WHERE work_id = ? AND id = ? AND run_generation = ? AND state = 'claimed' RETURNING sequence")
            .bind(data.kind()).bind(payload).bind(Utc::now().to_rfc3339())
            .bind(claim.intent.work_id.as_str()).bind(&claim.intent.id).bind(&claim.generation)
            .fetch_optional(&self.pool).await?;
        sequence.ok_or(WorkStoreError::NeedsAttention)
    }

    pub async fn run_events(
        &self,
        work_id: &WorkId,
        intent_id: &str,
        generation: &str,
        after: i64,
        limit: u32,
    ) -> Result<Vec<WorkRunEvent>> {
        if after < 0 || !(1..=MAX_PAGE).contains(&limit) || generation.is_empty() {
            return Err(WorkStoreError::InvalidInput("invalid run event cursor"));
        }
        let rows = sqlx::query("SELECT e.sequence, i.work_id, e.intent_id, e.generation, e.kind, e.payload, e.created_at FROM work_run_events e JOIN work_run_intents i ON i.id = e.intent_id WHERE i.work_id = ? AND e.intent_id = ? AND e.generation = ? AND e.sequence > ? ORDER BY e.sequence LIMIT ?")
            .bind(work_id.as_str()).bind(intent_id).bind(generation).bind(after).bind(i64::from(limit))
            .fetch_all(&self.pool).await?;
        rows.into_iter()
            .map(|row| {
                let kind: String = row.try_get("kind")?;
                let payload: String = row.try_get("payload")?;
                let data: WorkRunEventData = serde_json::from_str(&payload).map_err(|_| {
                    WorkStoreError::InvalidStoredState("invalid run event payload".into())
                })?;
                if kind != data.kind() {
                    return Err(WorkStoreError::InvalidStoredState(
                        "run event kind mismatch".into(),
                    ));
                }
                Ok(WorkRunEvent {
                    sequence: row.try_get("sequence")?,
                    work_id: row.try_get::<String, _>("work_id")?.parse()?,
                    intent_id: row.try_get("intent_id")?,
                    generation: row.try_get("generation")?,
                    data,
                    created_at: row.try_get("created_at")?,
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::artifact::{ArtifactRegistry, canonical_content, render_artifact};
    use crate::work_store::{WorkRunIntent, WorkRunIntentState};
    use uuid::Uuid;

    async fn claimed_fixture(store: &WorkStore, request: &str) -> ClaimedWorkRun {
        let work = store
            .create_from_first_message(request, "Assess example.test")
            .await
            .unwrap();
        let candidate_id = Uuid::new_v4().to_string();
        let intent_id = Uuid::new_v4().to_string();
        let generation = Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO roe_candidates (id, work_id, version, document, sha256, policy_sha256, created_at, context_turn_sequence) VALUES (?, ?, 1, ?, 'roe', 'policy', '2026-12-16T00:00:00Z', 1)")
            .bind(&candidate_id).bind(work.id.as_str()).bind(b"fixture".as_slice())
            .execute(&store.pool).await.unwrap();
        sqlx::query("INSERT INTO work_run_intents (id, work_id, client_request_id, candidate_id, roe_sha256, policy_sha256, context_turn_sequence, created_at, state, run_generation, claimed_at) VALUES (?, ?, ?, ?, 'roe', 'policy', 1, '2026-12-16T00:00:00Z', 'claimed', ?, '2026-12-16T00:00:00Z')")
            .bind(&intent_id).bind(work.id.as_str()).bind(request).bind(&candidate_id).bind(&generation)
            .execute(&store.pool).await.unwrap();
        ClaimedWorkRun {
            intent: WorkRunIntent {
                id: intent_id,
                work_id: work.id,
                client_request_id: request.into(),
                candidate_id,
                roe_sha256: "roe".into(),
                policy_sha256: "policy".into(),
                context_turn_sequence: 1,
                created_at: "2026-12-16T00:00:00Z".into(),
                state: WorkRunIntentState::Claimed,
            },
            generation,
        }
    }

    fn two_revision_finding() -> ArtifactRegistry {
        let cases: serde_json::Value =
            serde_json::from_str(include_str!("../../fixtures/artifact_registry_cases.json"))
                .unwrap();
        let mut registry: ArtifactRegistry =
            serde_json::from_value(cases["renamed_committed_registry"].clone()).unwrap();
        registry.materialized = true;
        registry
    }

    fn finding_with_evidence() -> ArtifactRegistry {
        let cases: serde_json::Value =
            serde_json::from_str(include_str!("../../fixtures/artifact_registry_cases.json"))
                .unwrap();
        let mut registry: ArtifactRegistry =
            serde_json::from_value(cases["committed_registry"].clone()).unwrap();
        let artifact = registry.artifacts.values_mut().next().unwrap();
        artifact.draft.metadata.insert(
            "evidence_pointer".into(),
            serde_json::json!("evidence/proof.txt"),
        );
        let mut revision = artifact.revisions.pop().unwrap();
        revision.draft = artifact.draft.clone();
        revision.content_hash = sha256_hex(&canonical_content(&artifact.draft).unwrap());
        revision.markdown =
            render_artifact(artifact, revision.revision, &revision.content_hash).unwrap();
        revision.markdown_sha256 = sha256_hex(revision.markdown.as_bytes());
        artifact.revisions.push(revision);
        registry.materialized = true;
        registry
    }

    #[tokio::test]
    async fn run_history_is_ordered_and_exact_observation_is_work_bound() {
        let home = tempfile::tempdir().unwrap();
        let store = WorkStore::open(home.path()).await.unwrap();
        let first = claimed_fixture(&store, "history-first").await;
        let second_id = Uuid::new_v4().to_string();
        sqlx::query("UPDATE work_run_intents SET state = 'ended' WHERE id = ?")
            .bind(&first.intent.id)
            .execute(&store.pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO work_run_intents (id, work_id, client_request_id, candidate_id, roe_sha256, policy_sha256, context_turn_sequence, created_at, state) VALUES (?, ?, 'history-second', ?, 'roe', 'policy', 1, '2026-12-16T00:00:00Z', 'pending')")
            .bind(&second_id).bind(first.intent.work_id.as_str()).bind(&first.intent.candidate_id)
            .execute(&store.pool).await.unwrap();
        let latest = store
            .latest_run_snapshot(&first.intent.work_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(latest.intent_id, second_id);
        let page = store
            .run_history(&first.intent.work_id, None, 1)
            .await
            .unwrap();
        assert_eq!(page.len(), 1);
        assert_eq!(page[0].intent_id, second_id);
        assert_eq!(page[0].client_request_id, "history-second");
        sqlx::query("VACUUM").execute(&store.pool).await.unwrap();
        let older = store
            .run_history(&first.intent.work_id, Some(page[0].sequence), 1)
            .await
            .unwrap();
        assert_eq!(older[0].intent_id, first.intent.id);
        assert_eq!(older[0].client_request_id, first.intent.client_request_id);
        assert_eq!(
            store
                .run_snapshot(&first.intent.work_id, &first.intent.id)
                .await
                .unwrap()
                .unwrap()
                .state,
            "ended"
        );
        let other = store
            .create_from_first_message("history-other", "Assess other.test")
            .await
            .unwrap();
        assert!(
            store
                .run_snapshot(&other.id, &first.intent.id)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            store
                .run_history(&other.id, None, 20)
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn evidence_capture_is_atomic_and_bound_to_ended_finding_revision() {
        let home = tempfile::tempdir().unwrap();
        let store = WorkStore::open(home.path()).await.unwrap();
        let claim = claimed_fixture(&store, "evidence-atomic").await;
        assert!(store.begin_claim_execution(&claim).await.unwrap());
        let registry = finding_with_evidence();
        let artifact = registry.artifacts.values().next().unwrap();
        let revision = artifact.revisions.last().unwrap();
        let bytes = b"saved proof".to_vec();
        let mut capture = CapturedEvidence {
            finding_id: artifact.document_uuid.to_string(),
            revision: revision.revision,
            finding_hash: revision.content_hash.clone(),
            path: "evidence/proof.txt".into(),
            sha256: sha256_hex(&bytes),
            bytes,
        };
        capture.path = "evidence/other.txt".into();
        assert!(matches!(
            store
                .finish_claim_success_with_evidence(&claim, &registry, &[capture.clone()])
                .await,
            Err(WorkStoreError::InvalidInput(_))
        ));
        assert!(
            store
                .run_events(
                    &claim.intent.work_id,
                    &claim.intent.id,
                    &claim.generation,
                    0,
                    10
                )
                .await
                .unwrap()
                .is_empty()
        );
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM work_evidence")
            .fetch_one(&store.pool)
            .await
            .unwrap();
        assert_eq!(count, 0);
        capture.path = "evidence/proof.txt".into();
        store
            .finish_claim_success_with_evidence(&claim, &registry, &[capture])
            .await
            .unwrap();
        let events = store
            .run_events(
                &claim.intent.work_id,
                &claim.intent.id,
                &claim.generation,
                0,
                10,
            )
            .await
            .unwrap();
        assert_eq!(events.len(), 3);
        assert!(
            matches!(&events[0].data, WorkRunEventData::Evidence { finding_id: Some(id), revision: Some(1), .. } if id == &artifact.document_uuid.to_string())
        );
        let detail = store
            .evidence_detail(&claim.intent.work_id, events[0].sequence)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(detail.text.as_deref(), Some("saved proof"));
        assert_eq!(detail.sha256, sha256_hex(b"saved proof"));
        let other = claimed_fixture(&store, "evidence-other-work").await;
        assert!(
            store
                .evidence_detail(&other.intent.work_id, events[0].sequence)
                .await
                .unwrap()
                .is_none()
        );
        sqlx::query("UPDATE work_evidence SET content = ? WHERE event_sequence = ?")
            .bind(b"changed".as_slice())
            .bind(events[0].sequence)
            .execute(&store.pool)
            .await
            .unwrap();
        assert!(matches!(
            store
                .evidence_detail(&claim.intent.work_id, events[0].sequence)
                .await,
            Err(WorkStoreError::NeedsAttention)
        ));
    }

    #[tokio::test]
    async fn final_projection_commits_history_finding_and_status_together() {
        let home = tempfile::tempdir().unwrap();
        let store = WorkStore::open(home.path()).await.unwrap();
        let claim = claimed_fixture(&store, "artifact-final").await;
        assert!(store.begin_claim_execution(&claim).await.unwrap());
        let registry = two_revision_finding();
        let wrong = ClaimedWorkRun {
            generation: Uuid::new_v4().to_string(),
            ..claim.clone()
        };
        assert!(matches!(
            store
                .finish_claim_success_with_artifacts(&wrong, &registry)
                .await,
            Err(WorkStoreError::NeedsAttention)
        ));
        let mut pending = registry.clone();
        pending.materialized = false;
        assert!(matches!(
            store
                .finish_claim_success_with_artifacts(&claim, &pending)
                .await,
            Err(WorkStoreError::InvalidInput(_))
        ));
        let artifact = registry.artifacts.values().next().unwrap();
        let mut malformed = registry.clone();
        malformed
            .artifacts
            .get_mut(&artifact.document_uuid.to_string())
            .unwrap()
            .revisions[1]
            .previous_hash = Some("wrong".into());
        assert!(matches!(
            store
                .finish_claim_success_with_artifacts(&claim, &malformed)
                .await,
            Err(WorkStoreError::InvalidInput(_))
        ));
        assert!(
            store
                .run_events(
                    &claim.intent.work_id,
                    &claim.intent.id,
                    &claim.generation,
                    0,
                    10
                )
                .await
                .unwrap()
                .is_empty()
        );
        let count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM work_artifact_revisions WHERE work_id = ?")
                .bind(claim.intent.work_id.as_str())
                .fetch_one(&store.pool)
                .await
                .unwrap();
        assert_eq!(count, 0);
        store
            .finish_claim_success_with_artifacts(&claim, &registry)
            .await
            .unwrap();
        let count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM work_artifact_revisions WHERE work_id = ?")
                .bind(claim.intent.work_id.as_str())
                .fetch_one(&store.pool)
                .await
                .unwrap();
        assert_eq!(count, 2);
        let events = store
            .run_events(
                &claim.intent.work_id,
                &claim.intent.id,
                &claim.generation,
                0,
                10,
            )
            .await
            .unwrap();
        assert_eq!(events.len(), 2);
        assert!(
            matches!(&events[0].data, WorkRunEventData::Finding { id, severity, .. } if id == &artifact.document_uuid.to_string() && severity == "medium")
        );
        assert!(
            matches!(&events[1].data, WorkRunEventData::Status { state } if state == "completed")
        );
        let detail = store
            .finding_detail(&claim.intent.work_id, events[0].sequence)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(detail.id, artifact.document_uuid.to_string());
        assert_eq!(detail.revision, 2);
        assert_eq!(detail.title, artifact.draft.title);
        let other = claimed_fixture(&store, "finding-other-work").await;
        assert!(
            store
                .finding_detail(&other.intent.work_id, events[0].sequence)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            store
                .finding_detail(&claim.intent.work_id, events[1].sequence)
                .await
                .unwrap()
                .is_none()
        );
        assert!(matches!(
            store
                .finish_claim_success_with_artifacts(&claim, &registry)
                .await,
            Err(WorkStoreError::NeedsAttention)
        ));
        assert_eq!(
            store
                .run_events(
                    &claim.intent.work_id,
                    &claim.intent.id,
                    &claim.generation,
                    0,
                    10
                )
                .await
                .unwrap()
                .len(),
            2
        );
    }

    #[tokio::test]
    async fn finding_detail_rejects_corrupt_revision_and_legacy_event() {
        let home = tempfile::tempdir().unwrap();
        let store = WorkStore::open(home.path()).await.unwrap();
        let claim = claimed_fixture(&store, "finding-detail-corruption").await;
        assert!(store.begin_claim_execution(&claim).await.unwrap());
        let registry = two_revision_finding();
        store
            .finish_claim_success_with_artifacts(&claim, &registry)
            .await
            .unwrap();
        let events = store
            .run_events(
                &claim.intent.work_id,
                &claim.intent.id,
                &claim.generation,
                0,
                10,
            )
            .await
            .unwrap();
        let event = events[0].sequence;
        let document = registry
            .artifacts
            .values()
            .next()
            .unwrap()
            .document_uuid
            .to_string();
        let original_hash: String = sqlx::query_scalar("SELECT revision_hash FROM work_artifact_revisions WHERE work_id = ? AND document_uuid = ? AND revision = 2")
            .bind(claim.intent.work_id.as_str()).bind(&document).fetch_one(&store.pool).await.unwrap();
        sqlx::query("UPDATE work_artifact_revisions SET revision_hash = 'corrupt' WHERE work_id = ? AND document_uuid = ? AND revision = 2")
            .bind(claim.intent.work_id.as_str()).bind(&document).execute(&store.pool).await.unwrap();
        assert!(matches!(
            store.finding_detail(&claim.intent.work_id, event).await,
            Err(WorkStoreError::NeedsAttention)
        ));
        sqlx::query("UPDATE work_artifact_revisions SET revision_hash = ? WHERE work_id = ? AND document_uuid = ? AND revision = 2")
            .bind(original_hash).bind(claim.intent.work_id.as_str()).bind(&document).execute(&store.pool).await.unwrap();
        let mut changed = events[0].data.clone();
        if let WorkRunEventData::Finding { title, .. } = &mut changed {
            *title = "Changed title".into();
        }
        sqlx::query("UPDATE work_run_events SET payload = ? WHERE sequence = ?")
            .bind(serde_json::to_string(&changed).unwrap())
            .bind(event)
            .execute(&store.pool)
            .await
            .unwrap();
        assert!(matches!(
            store.finding_detail(&claim.intent.work_id, event).await,
            Err(WorkStoreError::NeedsAttention)
        ));
        sqlx::query("UPDATE work_run_events SET payload = ? WHERE sequence = ?")
            .bind(serde_json::to_string(&events[0].data).unwrap())
            .bind(event)
            .execute(&store.pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM work_artifact_revisions WHERE work_id = ? AND document_uuid = ? AND revision = 2")
            .bind(claim.intent.work_id.as_str()).bind(&document).execute(&store.pool).await.unwrap();
        assert!(matches!(
            store.finding_detail(&claim.intent.work_id, event).await,
            Err(WorkStoreError::NeedsAttention)
        ));

        let pending = claimed_fixture(&store, "finding-detail-pending").await;
        let pending_sequence = store
            .append_run_event(
                &pending,
                &WorkRunEventData::Finding {
                    id: document.clone(),
                    title: "Pending finding".into(),
                    severity: "medium".into(),
                    revision: Some(1),
                },
            )
            .await
            .unwrap();
        assert!(
            store
                .finding_detail(&pending.intent.work_id, pending_sequence)
                .await
                .unwrap()
                .is_none()
        );

        let legacy = claimed_fixture(&store, "finding-detail-legacy").await;
        assert!(store.begin_claim_execution(&legacy).await.unwrap());
        let sequence = store
            .append_run_event(
                &legacy,
                &WorkRunEventData::Finding {
                    id: document,
                    title: "Old finding".into(),
                    severity: "medium".into(),
                    revision: None,
                },
            )
            .await
            .unwrap();
        store.finish_claim_success(&legacy).await.unwrap();
        assert!(
            store
                .finding_detail(&legacy.intent.work_id, sequence)
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn final_projection_rejects_corrupt_pending_revision_without_ending_run() {
        for column in ["revision_hash", "content_hash"] {
            let home = tempfile::tempdir().unwrap();
            let store = WorkStore::open(home.path()).await.unwrap();
            let claim = claimed_fixture(&store, column).await;
            assert!(store.begin_claim_execution(&claim).await.unwrap());
            let registry = two_revision_finding();
            let artifact = registry.artifacts.values().next().unwrap();
            let first = crate::artifact::Artifact {
                draft: artifact.revisions[0].draft.clone(),
                revisions: artifact.revisions[..1].to_vec(),
                ..artifact.clone()
            };
            store
                .prepare_artifact_revision(&claim, &first)
                .await
                .unwrap();
            let query = match column {
                "revision_hash" => {
                    "UPDATE work_artifact_revisions SET revision_hash = 'corrupt' WHERE work_id = ?"
                }
                _ => {
                    "UPDATE work_artifact_revisions SET content_hash = 'corrupt' WHERE work_id = ?"
                }
            };
            sqlx::query(query)
                .bind(claim.intent.work_id.as_str())
                .execute(&store.pool)
                .await
                .unwrap();
            assert!(matches!(
                store
                    .finish_claim_success_with_artifacts(&claim, &registry)
                    .await,
                Err(WorkStoreError::NeedsAttention)
            ));
            assert_eq!(
                store
                    .latest_run_snapshot(&claim.intent.work_id)
                    .await
                    .unwrap()
                    .unwrap()
                    .state,
                "claimed"
            );
            assert!(
                store
                    .run_events(
                        &claim.intent.work_id,
                        &claim.intent.id,
                        &claim.generation,
                        0,
                        10
                    )
                    .await
                    .unwrap()
                    .is_empty()
            );
            let count: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM work_artifact_revisions WHERE work_id = ?",
            )
            .bind(claim.intent.work_id.as_str())
            .fetch_one(&store.pool)
            .await
            .unwrap();
            assert_eq!(count, 1);
        }
    }

    #[tokio::test]
    async fn completion_requires_invocation_and_commits_terminal_event_once() {
        let home = tempfile::tempdir().unwrap();
        let store = WorkStore::open(home.path()).await.unwrap();
        let claim = claimed_fixture(&store, "terminal-a").await;
        let no_start = store.finish_claim_success(&claim).await;
        assert!(matches!(no_start, Err(WorkStoreError::NeedsAttention)));
        assert!(
            store
                .run_events(
                    &claim.intent.work_id,
                    &claim.intent.id,
                    &claim.generation,
                    0,
                    10
                )
                .await
                .unwrap()
                .is_empty()
        );

        assert!(store.begin_claim_execution(&claim).await.unwrap());
        let first = store
            .append_run_event(
                &claim,
                &WorkRunEventData::Progress {
                    role: "decepticon".into(),
                    summary: "Running".into(),
                },
            )
            .await
            .unwrap();
        let mut wrong = claim.clone();
        wrong.generation = uuid::Uuid::new_v4().to_string();
        assert!(matches!(
            store.finish_claim_success(&wrong).await,
            Err(WorkStoreError::NeedsAttention)
        ));
        assert_eq!(
            store
                .run_events(
                    &claim.intent.work_id,
                    &claim.intent.id,
                    &claim.generation,
                    0,
                    10
                )
                .await
                .unwrap()
                .len(),
            1
        );
        let terminal = store.finish_claim_success(&claim).await.unwrap();
        assert!(terminal > first);
        assert!(matches!(
            store.finish_claim_success(&claim).await,
            Err(WorkStoreError::NeedsAttention)
        ));
        assert!(matches!(
            store
                .append_run_event(
                    &claim,
                    &WorkRunEventData::Status {
                        state: "late".into()
                    }
                )
                .await,
            Err(WorkStoreError::NeedsAttention)
        ));
        drop(store);

        let reopened = WorkStore::open(home.path()).await.unwrap();
        let snapshot = reopened
            .latest_run_snapshot(&claim.intent.work_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(snapshot.state, "ended");
        let events = reopened
            .run_events(
                &claim.intent.work_id,
                &claim.intent.id,
                &claim.generation,
                0,
                10,
            )
            .await
            .unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].sequence, first);
        assert_eq!(events[1].sequence, terminal);
        assert_eq!(
            events[1].data,
            WorkRunEventData::Status {
                state: "completed".into()
            }
        );
    }

    #[tokio::test]
    async fn events_are_durable_paged_and_bound_to_exact_claim() {
        let home = tempfile::tempdir().unwrap();
        let store = WorkStore::open(home.path()).await.unwrap();
        let claim = claimed_fixture(&store, "run-a").await;
        let other = claimed_fixture(&store, "run-b").await;
        let snapshot = store
            .latest_run_snapshot(&claim.intent.work_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(snapshot.intent_id, claim.intent.id);
        assert_eq!(
            snapshot.generation.as_deref(),
            Some(claim.generation.as_str())
        );
        assert_eq!(snapshot.state, "claimed");
        let first = WorkRunEventData::Assistant {
            role: "decepticon".into(),
            text: "Started".into(),
        };
        let second = WorkRunEventData::Finding {
            id: "finding-1".into(),
            title: "Test finding".into(),
            severity: "high".into(),
            revision: None,
        };
        let first_cursor = store.append_run_event(&claim, &first).await.unwrap();
        let second_cursor = store.append_run_event(&claim, &second).await.unwrap();
        assert!(second_cursor > first_cursor);
        let mut wrong = claim.clone();
        wrong.generation = other.generation.clone();
        assert!(matches!(
            store.append_run_event(&wrong, &first).await,
            Err(WorkStoreError::NeedsAttention)
        ));
        assert!(
            store
                .run_events(
                    &other.intent.work_id,
                    &claim.intent.id,
                    &claim.generation,
                    0,
                    10
                )
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            store
                .run_events(
                    &claim.intent.work_id,
                    &claim.intent.id,
                    &other.generation,
                    0,
                    10
                )
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            store
                .mark_claim_attention(&claim.intent.work_id, &claim.intent.id, &claim.generation)
                .await
                .unwrap()
        );
        assert!(matches!(
            store.append_run_event(&claim, &first).await,
            Err(WorkStoreError::NeedsAttention)
        ));
        drop(store);
        let reopened = WorkStore::open(home.path()).await.unwrap();
        let snapshot = reopened
            .latest_run_snapshot(&claim.intent.work_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(snapshot.state, "needs_attention");
        let page = reopened
            .run_events(
                &claim.intent.work_id,
                &claim.intent.id,
                &claim.generation,
                0,
                1,
            )
            .await
            .unwrap();
        assert_eq!(page.len(), 1);
        assert_eq!(page[0].data, first);
        let next = reopened
            .run_events(
                &claim.intent.work_id,
                &claim.intent.id,
                &claim.generation,
                page[0].sequence,
                1,
            )
            .await
            .unwrap();
        assert_eq!(next.len(), 1);
        assert_eq!(next[0].data, second);
        assert!(
            reopened
                .run_events(
                    &claim.intent.work_id,
                    &claim.intent.id,
                    &claim.generation,
                    next[0].sequence,
                    1
                )
                .await
                .unwrap()
                .is_empty()
        );
        assert!(matches!(
            reopened
                .run_events(
                    &claim.intent.work_id,
                    &claim.intent.id,
                    &claim.generation,
                    0,
                    101
                )
                .await,
            Err(WorkStoreError::InvalidInput(_))
        ));
    }

    #[tokio::test]
    async fn v8_index_migrates_to_event_ledger() {
        let home = tempfile::tempdir().unwrap();
        let store = WorkStore::open(home.path()).await.unwrap();
        sqlx::query("DROP TRIGGER work_run_intents_order_insert")
            .execute(&store.pool)
            .await
            .unwrap();
        for table in [
            "DROP TABLE work_browser_frames",
            "DROP TABLE work_run_order",
            "DROP TABLE work_run_instruments",
            "DROP TABLE work_instrument_requests",
            "DROP TABLE work_instrument_selection",
            "DROP TABLE work_evidence",
            "DROP TABLE work_artifact_revisions",
        ] {
            sqlx::query(table).execute(&store.pool).await.unwrap();
        }
        sqlx::query("DROP TABLE work_run_invocations")
            .execute(&store.pool)
            .await
            .unwrap();
        let work = store
            .create_from_first_message("old-work", "Assess example.test")
            .await
            .unwrap();
        sqlx::query("DROP TABLE work_run_events")
            .execute(&store.pool)
            .await
            .unwrap();
        sqlx::query("PRAGMA user_version = 8")
            .execute(&store.pool)
            .await
            .unwrap();
        drop(store);
        let reopened = WorkStore::open(home.path()).await.unwrap();
        let version: i64 = sqlx::query_scalar("PRAGMA user_version")
            .fetch_one(&reopened.pool)
            .await
            .unwrap();
        assert_eq!(version, 15);
        assert!(
            reopened
                .run_events(&work.id, "missing", "generation", 0, 1)
                .await
                .unwrap()
                .is_empty()
        );
    }
}
