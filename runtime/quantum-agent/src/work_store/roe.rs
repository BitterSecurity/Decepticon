use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::Row;
use uuid::Uuid;

use super::provisioning::prepare_work_paths;
use super::{Result, WorkId, WorkStore, WorkStoreError};
use crate::engagement::scope::normalize_scope;
use crate::operator_api::roe_preflight::preflight_reviewed;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RoeCandidate {
    pub id: String,
    pub work_id: WorkId,
    pub version: i64,
    pub context_turn_sequence: i64,
    pub document: Vec<u8>,
    pub sha256: String,
    pub policy_sha256: String,
    pub source_turn_id: Option<String>,
    pub source_workflow_revision: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ExpectedTurn {
    pub id: String,
    pub sequence: i64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ExpectedCandidate {
    pub id: String,
    pub version: i64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RoeApproval {
    pub candidate_id: String,
    pub sha256: String,
    pub policy_sha256: String,
    pub publication_state: String,
    pub context_turn_sequence: i64,
    pub operator_action_id: String,
}

#[cfg(unix)]
fn operator_identity(home: &std::path::Path) -> Result<String> {
    use std::os::unix::fs::MetadataExt;
    Ok(format!("unix-uid:{}", std::fs::metadata(home)?.uid()))
}

#[cfg(windows)]
fn operator_identity(_home: &std::path::Path) -> Result<String> {
    super::windows_security::user_sid()
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ScopeDraft {
    pub client: String,
    pub authorization_reference: String,
    pub start_date: String,
    pub end_date: String,
    pub testing_window: String,
    pub engagement_type: String,
    pub in_scope: Vec<String>,
    pub out_of_scope: Vec<String>,
    pub authorized_windows: Vec<[String; 2]>,
    #[serde(default)]
    pub prohibited_actions: Vec<String>,
    #[serde(default)]
    pub permitted_actions: Vec<String>,
}

impl ScopeDraft {
    fn document(&self, work_id: &WorkId) -> Result<Vec<u8>> {
        let normalized = normalize_scope(&self.in_scope, &self.out_of_scope)
            .map_err(WorkStoreError::InvalidProposal)?;
        if !normalized.dropped.is_empty() {
            return Err(WorkStoreError::InvalidProposal(
                "a target cannot be enforced".into(),
            ));
        }
        let entries = |items: &[String]| {
            items
                .iter()
                .map(|target| json!({"target": target, "type": "target"}))
                .collect::<Vec<_>>()
        };
        let document = json!({
            "engagement_name": work_id.as_str(),
            "client": self.client,
            "authorization_reference": self.authorization_reference,
            "start_date": self.start_date,
            "end_date": self.end_date,
            "engagement_type": self.engagement_type,
            "testing_window": self.testing_window,
            "in_scope": entries(&normalized.in_scope),
            "out_of_scope": entries(&normalized.out_of_scope),
            "prohibited_actions": self.prohibited_actions,
            "permitted_actions": self.permitted_actions,
            "machine_enforcement": {
                "in_scope": normalized.in_scope,
                "out_of_scope": normalized.out_of_scope,
                "authorized_windows": self.authorized_windows,
            }
        });
        serde_json::to_vec(&document)
            .map_err(|_| WorkStoreError::InvalidInput("cannot encode RoE draft"))
    }
}

impl WorkStore {
    /// Inspect the stored receipt without publishing files or changing work state.
    pub async fn roe_approval(&self, work_id: &WorkId) -> Result<Option<RoeApproval>> {
        let row = sqlx::query(
            "SELECT candidate_id, sha256, policy_sha256, publication_state, context_turn_sequence, operator_action_id FROM roe_approvals WHERE work_id = ?",
        )
        .bind(work_id.as_str())
        .fetch_optional(&self.pool)
        .await?;
        row.map(|row| {
            Ok(RoeApproval {
                candidate_id: row.try_get("candidate_id")?,
                sha256: row.try_get("sha256")?,
                policy_sha256: row.try_get("policy_sha256")?,
                publication_state: row.try_get("publication_state")?,
                context_turn_sequence: row.try_get("context_turn_sequence")?,
                operator_action_id: row.try_get("operator_action_id")?,
            })
        })
        .transpose()
    }

    async fn publish_approved_roe(&self, work_id: &WorkId, bytes: &[u8]) -> Result<()> {
        let nonce: String = sqlx::query_scalar("SELECT owner_nonce FROM works WHERE id = ?")
            .bind(work_id.as_str())
            .fetch_one(&self.pool)
            .await?;
        let paths = self
            .paths(work_id)
            .await?
            .ok_or(WorkStoreError::NeedsAttention)?;
        let held = prepare_work_paths(&self.home, &paths, work_id, &nonce, false)?;
        held.recheck(&self.home, &paths, work_id, &nonce)?;
        held.publish_roe(&paths, bytes)?;
        held.recheck(&self.home, &paths, work_id, &nonce)
    }

    async fn mark_roe_attention(&self, work_id: &WorkId) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "UPDATE roe_approvals SET publication_state = 'needs_attention' WHERE work_id = ?",
        )
        .bind(work_id.as_str())
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE works SET state = 'needs_attention' WHERE id = ? AND state IN ('interviewing', 'approval_pending', 'approved')",
        )
        .bind(work_id.as_str())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn approve_roe(
        &self,
        work_id: &WorkId,
        candidate_id: &str,
        displayed_sha: &str,
    ) -> Result<RoeApproval> {
        let mut transaction = self.pool.begin().await?;
        let state: Option<String> = sqlx::query_scalar("SELECT state FROM works WHERE id = ?")
            .bind(work_id.as_str())
            .fetch_optional(&mut *transaction)
            .await?;
        if matches!(state.as_deref(), Some("approval_pending" | "approved")) {
            let receipt: Option<(String, String)> =
                sqlx::query_as("SELECT candidate_id, sha256 FROM roe_approvals WHERE work_id = ?")
                    .bind(work_id.as_str())
                    .fetch_optional(&mut *transaction)
                    .await?;
            drop(transaction);
            return match receipt {
                Some((id, sha)) if id == candidate_id && sha == displayed_sha => {
                    self.reconcile_roe_approval(work_id).await
                }
                Some(_) => Err(WorkStoreError::RequestConflict),
                None => Err(WorkStoreError::NeedsAttention),
            };
        }
        if state.as_deref() != Some("interviewing") {
            return Err(WorkStoreError::NeedsAttention);
        }
        let row = sqlx::query("SELECT id, document, sha256, policy_sha256, source_turn_id, source_workflow_revision, context_turn_sequence FROM roe_candidates WHERE work_id = ? ORDER BY version DESC LIMIT 1")
            .bind(work_id.as_str()).fetch_optional(&mut *transaction).await?
            .ok_or(WorkStoreError::NeedsAttention)?;
        let id: String = row.try_get("id")?;
        let document: Vec<u8> = row.try_get("document")?;
        let sha256: String = row.try_get("sha256")?;
        let policy_sha256: String = row.try_get("policy_sha256")?;
        let source_turn_id: Option<String> = row.try_get("source_turn_id")?;
        let source_revision: Option<String> = row.try_get("source_workflow_revision")?;
        let context_sequence: Option<i64> = row.try_get("context_turn_sequence")?;
        if id != candidate_id || sha256 != displayed_sha {
            return Err(WorkStoreError::RequestConflict);
        }
        let latest_turn: Option<(i64, String)> = sqlx::query_as("SELECT sequence, state FROM intake_turns WHERE work_id = ? ORDER BY sequence DESC LIMIT 1")
            .bind(work_id.as_str()).fetch_optional(&mut *transaction).await?;
        if !matches!((context_sequence, latest_turn), (Some(bound), Some((latest, state))) if bound == latest && state == "completed")
        {
            return Err(WorkStoreError::NeedsAttention);
        }
        let unresolved: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM intake_turns WHERE work_id = ? AND state != 'completed'",
        )
        .bind(work_id.as_str())
        .fetch_one(&mut *transaction)
        .await?;
        if unresolved != 0 {
            return Err(WorkStoreError::NeedsAttention);
        }
        if let Some(source_turn_id) = source_turn_id {
            let latest_revision: Option<String> = sqlx::query_scalar("SELECT c.workflow_revision FROM intake_turns t JOIN intake_conversations c ON c.work_id = t.work_id WHERE t.work_id = ? AND t.id = ? AND t.state = 'completed' AND t.sequence = (SELECT MAX(sequence) FROM intake_turns WHERE work_id = ?)")
                .bind(work_id.as_str()).bind(source_turn_id).bind(work_id.as_str())
                .fetch_optional(&mut *transaction).await?;
            if latest_revision != source_revision {
                return Err(WorkStoreError::NeedsAttention);
            }
        }
        let checked = match preflight_reviewed(&document, work_id.as_str()).await {
            Ok(value) => value,
            Err(reason) => {
                drop(transaction);
                self.mark_roe_attention(work_id).await?;
                return Err(WorkStoreError::InvalidProposal(reason));
            }
        };
        if checked.sha256 != sha256 || checked.policy_sha256 != policy_sha256 {
            drop(transaction);
            self.mark_roe_attention(work_id).await?;
            return Err(WorkStoreError::NeedsAttention);
        }
        let existing: Option<(String, String)> =
            sqlx::query_as("SELECT candidate_id, sha256 FROM roe_approvals WHERE work_id = ?")
                .bind(work_id.as_str())
                .fetch_optional(&mut *transaction)
                .await?;
        if let Some((old_id, old_sha)) = existing {
            if old_id != id || old_sha != sha256 {
                return Err(WorkStoreError::RequestConflict);
            }
        } else {
            let profile = operator_identity(&self.home)?;
            let action_id = Uuid::new_v4().to_string();
            sqlx::query("INSERT INTO roe_approvals (work_id, candidate_id, context_turn_sequence, document, sha256, policy_sha256, approved_at, operator_id, operator_action_id, publication_state) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 'pending')")
                .bind(work_id.as_str()).bind(&id).bind(context_sequence).bind(&document).bind(&sha256).bind(&policy_sha256)
                .bind(chrono::Utc::now().to_rfc3339()).bind(profile).bind(action_id).execute(&mut *transaction).await?;
        }
        let transitioned = sqlx::query(
            "UPDATE works SET state = 'approval_pending' WHERE id = ? AND state = 'interviewing'",
        )
        .bind(work_id.as_str())
        .execute(&mut *transaction)
        .await?
        .rows_affected();
        if transitioned != 1 {
            return Err(WorkStoreError::NeedsAttention);
        }
        transaction.commit().await?;
        self.reconcile_roe_approval(work_id).await
    }

    pub async fn reconcile_roe_approval(&self, work_id: &WorkId) -> Result<RoeApproval> {
        let state: Option<String> = sqlx::query_scalar("SELECT state FROM works WHERE id = ?")
            .bind(work_id.as_str())
            .fetch_optional(&self.pool)
            .await?;
        if !matches!(state.as_deref(), Some("approval_pending" | "approved")) {
            return Err(WorkStoreError::NeedsAttention);
        }
        let row = sqlx::query("SELECT a.candidate_id, a.document, a.sha256, a.policy_sha256, a.publication_state, a.context_turn_sequence, a.operator_action_id, c.document AS candidate_document, c.sha256 AS candidate_sha256, c.policy_sha256 AS candidate_policy_sha256, c.context_turn_sequence AS candidate_turn_sequence FROM roe_approvals a JOIN roe_candidates c ON c.id = a.candidate_id AND c.work_id = a.work_id WHERE a.work_id = ?")
            .bind(work_id.as_str()).fetch_optional(&self.pool).await?.ok_or(WorkStoreError::NeedsAttention)?;
        let approval = RoeApproval {
            candidate_id: row.try_get("candidate_id")?,
            sha256: row.try_get("sha256")?,
            policy_sha256: row.try_get("policy_sha256")?,
            publication_state: row.try_get("publication_state")?,
            context_turn_sequence: row.try_get("context_turn_sequence")?,
            operator_action_id: row.try_get("operator_action_id")?,
        };
        if approval.publication_state == "needs_attention" {
            return Err(WorkStoreError::NeedsAttention);
        }
        let document: Vec<u8> = row.try_get("document")?;
        let candidate_document: Vec<u8> = row.try_get("candidate_document")?;
        let candidate_sha: String = row.try_get("candidate_sha256")?;
        let candidate_policy_sha: String = row.try_get("candidate_policy_sha256")?;
        let candidate_sequence: i64 = row.try_get("candidate_turn_sequence")?;
        if document != candidate_document
            || approval.sha256 != candidate_sha
            || approval.policy_sha256 != candidate_policy_sha
            || approval.context_turn_sequence != candidate_sequence
        {
            self.mark_roe_attention(work_id).await?;
            return Err(WorkStoreError::NeedsAttention);
        }
        let context_sequence: Option<i64> = Some(row.try_get("context_turn_sequence")?);
        let latest_turn: Option<(i64, String)> = sqlx::query_as("SELECT sequence, state FROM intake_turns WHERE work_id = ? ORDER BY sequence DESC LIMIT 1")
            .bind(work_id.as_str()).fetch_optional(&self.pool).await?;
        if !matches!((context_sequence, latest_turn), (Some(bound), Some((latest, state))) if bound == latest && state == "completed")
        {
            self.mark_roe_attention(work_id).await?;
            return Err(WorkStoreError::NeedsAttention);
        }
        let unresolved: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM intake_turns WHERE work_id = ? AND state != 'completed'",
        )
        .bind(work_id.as_str())
        .fetch_one(&self.pool)
        .await?;
        if unresolved != 0 {
            self.mark_roe_attention(work_id).await?;
            return Err(WorkStoreError::NeedsAttention);
        }
        let checked = match preflight_reviewed(&document, work_id.as_str()).await {
            Ok(value) => value,
            Err(reason) => {
                self.mark_roe_attention(work_id).await?;
                return Err(WorkStoreError::InvalidProposal(reason));
            }
        };
        if checked.sha256 != approval.sha256 || checked.policy_sha256 != approval.policy_sha256 {
            self.mark_roe_attention(work_id).await?;
            return Err(WorkStoreError::NeedsAttention);
        }
        if let Err(error) = self.publish_approved_roe(work_id, &document).await {
            self.mark_roe_attention(work_id).await?;
            return Err(error);
        }
        let mut transaction = self.pool.begin().await?;
        sqlx::query("UPDATE roe_approvals SET publication_state = 'approved' WHERE work_id = ? AND publication_state IN ('pending', 'approved')")
            .bind(work_id.as_str())
            .execute(&mut *transaction)
            .await?;
        sqlx::query("UPDATE works SET state = 'approved' WHERE id = ? AND state IN ('approval_pending', 'approved')")
            .bind(work_id.as_str())
            .execute(&mut *transaction)
            .await?;
        transaction.commit().await?;
        Ok(RoeApproval {
            publication_state: "approved".into(),
            ..approval
        })
    }

    pub async fn propose_roe_draft(
        &self,
        work_id: &WorkId,
        draft: &ScopeDraft,
    ) -> Result<RoeCandidate> {
        let document = draft.document(work_id)?;
        self.propose_roe(work_id, &document).await
    }
    pub async fn propose_roe_draft_checked(
        &self,
        work_id: &WorkId,
        draft: &ScopeDraft,
        expected_turn: &ExpectedTurn,
        expected_candidate: Option<&ExpectedCandidate>,
    ) -> Result<RoeCandidate> {
        let document = draft.document(work_id)?;
        self.propose_roe_internal(
            work_id,
            &document,
            None,
            Some((expected_turn, expected_candidate)),
        )
        .await
    }
    pub async fn propose_roe_suggestion(
        &self,
        work_id: &WorkId,
        source_turn_id: &str,
        expected_candidate_id: Option<&str>,
        draft: &ScopeDraft,
    ) -> Result<RoeCandidate> {
        let document = draft.document(work_id)?;
        self.propose_roe_with_source(
            work_id,
            &document,
            Some((source_turn_id, expected_candidate_id)),
        )
        .await
    }
    /// An untrusted model suggestion or operator edit becomes a candidate only
    /// after strict reviewed-document preflight. It never grants authority.
    pub async fn propose_roe(&self, work_id: &WorkId, document: &[u8]) -> Result<RoeCandidate> {
        self.propose_roe_with_source(work_id, document, None).await
    }

    async fn propose_roe_with_source(
        &self,
        work_id: &WorkId,
        document: &[u8],
        source: Option<(&str, Option<&str>)>,
    ) -> Result<RoeCandidate> {
        self.propose_roe_internal(work_id, document, source, None)
            .await
    }

    async fn propose_roe_internal(
        &self,
        work_id: &WorkId,
        document: &[u8],
        source: Option<(&str, Option<&str>)>,
        manual: Option<(&ExpectedTurn, Option<&ExpectedCandidate>)>,
    ) -> Result<RoeCandidate> {
        let checked = preflight_reviewed(document, work_id.as_str())
            .await
            .map_err(WorkStoreError::InvalidProposal)?;
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let state: Option<String> = sqlx::query_scalar("SELECT state FROM works WHERE id = ?")
            .bind(work_id.as_str())
            .fetch_optional(&mut *transaction)
            .await?;
        if state.as_deref() != Some("interviewing") {
            return Err(WorkStoreError::NeedsAttention);
        }
        let approved: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM roe_approvals WHERE work_id = ?")
                .bind(work_id.as_str())
                .fetch_one(&mut *transaction)
                .await?;
        if approved != 0 {
            return Err(WorkStoreError::NeedsAttention);
        }
        let source_turn_id = source.map(|(turn, _)| turn);
        if let Some((_, expected_id)) = source {
            let latest: Option<(String, Option<String>)> = sqlx::query_as("SELECT id, source_turn_id FROM roe_candidates WHERE work_id = ? ORDER BY version DESC LIMIT 1")
                .bind(work_id.as_str()).fetch_optional(&mut *transaction).await?;
            if latest.as_ref().map(|(id, _)| id.as_str()) != expected_id
                || latest.is_some_and(|(_, source_id)| source_id.is_none())
            {
                return Err(WorkStoreError::RequestConflict);
            }
        }
        if let Some((expected_turn, expected_candidate)) = manual {
            let latest: Option<(String, i64)> = sqlx::query_as("SELECT id, version FROM roe_candidates WHERE work_id = ? ORDER BY version DESC LIMIT 1")
                .bind(work_id.as_str()).fetch_optional(&mut *transaction).await?;
            if latest.as_ref().map(|(id, version)| (id.as_str(), *version))
                != expected_candidate.map(|candidate| (candidate.id.as_str(), candidate.version))
            {
                return Err(WorkStoreError::RequestConflict);
            }
            let latest_turn: Option<(String, i64, String)> = sqlx::query_as("SELECT id, sequence, state FROM intake_turns WHERE work_id = ? ORDER BY sequence DESC LIMIT 1")
                .bind(work_id.as_str()).fetch_optional(&mut *transaction).await?;
            if !matches!(latest_turn, Some((id, sequence, state)) if id == expected_turn.id && sequence == expected_turn.sequence && state == "completed")
            {
                return Err(WorkStoreError::RequestConflict);
            }
            let unresolved: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM intake_turns WHERE work_id = ? AND state != 'completed'",
            )
            .bind(work_id.as_str())
            .fetch_one(&mut *transaction)
            .await?;
            if unresolved != 0 {
                return Err(WorkStoreError::RequestConflict);
            }
        }
        let source_workflow_revision: Option<String> = if let Some(turn_id) = source_turn_id {
            sqlx::query_scalar("SELECT c.workflow_revision FROM intake_turns t JOIN intake_conversations c ON c.work_id = t.work_id WHERE t.work_id = ? AND t.id = ? AND t.state = 'completed' AND t.sequence = (SELECT MAX(sequence) FROM intake_turns WHERE work_id = ?)")
                .bind(work_id.as_str()).bind(turn_id).bind(work_id.as_str())
                .fetch_optional(&mut *transaction).await?
                .ok_or(WorkStoreError::NeedsAttention)
                .map(Some)?
        } else {
            None
        };
        let (context_turn_sequence, context_state): (i64, String) =
            sqlx::query_as("SELECT sequence, state FROM intake_turns WHERE work_id = ? ORDER BY sequence DESC LIMIT 1")
                .bind(work_id.as_str())
                .fetch_optional(&mut *transaction)
                .await?
                .ok_or(WorkStoreError::NeedsAttention)?;
        if context_state != "completed" {
            return Err(WorkStoreError::NeedsAttention);
        }
        let version: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(version), 0) + 1 FROM roe_candidates WHERE work_id = ?",
        )
        .bind(work_id.as_str())
        .fetch_one(&mut *transaction)
        .await?;
        let id = Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO roe_candidates (id, work_id, version, document, sha256, policy_sha256, created_at, source_turn_id, source_workflow_revision, context_turn_sequence) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)")
            .bind(&id).bind(work_id.as_str()).bind(version).bind(document)
            .bind(&checked.sha256).bind(&checked.policy_sha256)
            .bind(chrono::Utc::now().to_rfc3339()).bind(source_turn_id).bind(&source_workflow_revision).bind(context_turn_sequence).execute(&mut *transaction).await?;
        transaction.commit().await?;
        Ok(RoeCandidate {
            id,
            work_id: work_id.clone(),
            version,
            context_turn_sequence,
            document: document.to_vec(),
            sha256: checked.sha256,
            policy_sha256: checked.policy_sha256,
            source_turn_id: source_turn_id.map(str::to_owned),
            source_workflow_revision,
        })
    }

    pub async fn latest_roe_candidate(&self, work_id: &WorkId) -> Result<Option<RoeCandidate>> {
        let row = sqlx::query("SELECT id, version, context_turn_sequence, document, sha256, policy_sha256, source_turn_id, source_workflow_revision FROM roe_candidates WHERE work_id = ? ORDER BY version DESC LIMIT 1")
            .bind(work_id.as_str()).fetch_optional(&self.pool).await?;
        row.map(|row| {
            Ok(RoeCandidate {
                id: row.try_get("id")?,
                work_id: work_id.clone(),
                version: row.try_get("version")?,
                context_turn_sequence: row.try_get("context_turn_sequence")?,
                document: row.try_get("document")?,
                sha256: row.try_get("sha256")?,
                policy_sha256: row.try_get("policy_sha256")?,
                source_turn_id: row.try_get("source_turn_id")?,
                source_workflow_revision: row.try_get("source_workflow_revision")?,
            })
        })
        .transpose()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::work_store::WorkState;

    fn draft() -> ScopeDraft {
        ScopeDraft {
            client: "Synthetic client".into(),
            authorization_reference: "Synthetic authorization".into(),
            start_date: "2026-12-15".into(),
            end_date: "2026-12-22".into(),
            testing_window: "UTC window".into(),
            engagement_type: "external".into(),
            in_scope: vec!["example.test".into()],
            out_of_scope: vec![],
            authorized_windows: vec![[
                "2026-12-15T00:00:00Z".into(),
                "2026-12-22T00:00:00Z".into(),
            ]],
            prohibited_actions: vec![],
            permitted_actions: vec![],
        }
    }

    async fn ready() -> (tempfile::TempDir, WorkStore, WorkId) {
        let home = tempfile::tempdir().unwrap();
        let store = WorkStore::open(home.path()).await.unwrap();
        let work = store
            .create_from_first_message("first", "Assess example.test")
            .await
            .unwrap();
        store.provision(&work.id).await.unwrap();
        let turn = store
            .claim_intake_turn(&work.id, "test-model")
            .await
            .unwrap()
            .unwrap();
        store
            .complete_intake_turn(&turn, "Review scope before approval.")
            .await
            .unwrap();
        (home, store, work.id)
    }

    #[tokio::test]
    async fn manual_proposal_rejects_stale_turn_and_candidate_and_accepts_matching_context() {
        let (_home, store, id) = ready().await;
        let first_turn = store
            .intake_timeline(&id, 0, 1)
            .await
            .unwrap()
            .unwrap()
            .pop()
            .unwrap();
        let expected = ExpectedTurn {
            id: first_turn.id,
            sequence: first_turn.sequence,
        };
        let first = store
            .propose_roe_draft_checked(&id, &draft(), &expected, None)
            .await
            .unwrap();
        assert_eq!(first.context_turn_sequence, expected.sequence);
        assert!(matches!(
            store
                .propose_roe_draft_checked(&id, &draft(), &expected, None)
                .await,
            Err(WorkStoreError::RequestConflict)
        ));
        let candidate = ExpectedCandidate {
            id: first.id.clone(),
            version: first.version,
        };
        let second = store
            .propose_roe_draft_checked(&id, &draft(), &expected, Some(&candidate))
            .await
            .unwrap();
        assert_eq!(second.document, first.document);
        assert!(matches!(
            store
                .propose_roe_draft_checked(&id, &draft(), &expected, Some(&candidate))
                .await,
            Err(WorkStoreError::RequestConflict)
        ));
        let pending = store
            .submit_intake_turn(&id, "next", "Change scope")
            .await
            .unwrap()
            .unwrap();
        let latest = ExpectedCandidate {
            id: second.id,
            version: second.version,
        };
        assert!(matches!(
            store
                .propose_roe_draft_checked(&id, &draft(), &expected, Some(&latest))
                .await,
            Err(WorkStoreError::RequestConflict)
        ));
        let claimed = store
            .claim_intake_turn(&id, "test-model")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(claimed.id, pending.id);
        store
            .complete_intake_turn(&claimed, "Scope changed")
            .await
            .unwrap();
        assert!(matches!(
            store
                .propose_roe_draft_checked(&id, &draft(), &expected, Some(&latest))
                .await,
            Err(WorkStoreError::RequestConflict)
        ));
        let current = ExpectedTurn {
            id: pending.id,
            sequence: pending.sequence,
        };
        let third = store
            .propose_roe_draft_checked(&id, &draft(), &current, Some(&latest))
            .await
            .unwrap();
        assert_eq!(third.context_turn_sequence, current.sequence);
    }

    #[tokio::test]
    async fn concurrent_stores_admit_only_one_candidate_for_same_expected_state() {
        let (home, first_store, id) = ready().await;
        let second_store = WorkStore::open(home.path()).await.unwrap();
        let turn = first_store
            .intake_timeline(&id, 0, 1)
            .await
            .unwrap()
            .unwrap()
            .pop()
            .unwrap();
        let expected = ExpectedTurn {
            id: turn.id,
            sequence: turn.sequence,
        };
        let proposal = draft();
        let (first, second) = tokio::join!(
            first_store.propose_roe_draft_checked(&id, &proposal, &expected, None),
            second_store.propose_roe_draft_checked(&id, &proposal, &expected, None),
        );
        assert_eq!(first.is_ok() as u8 + second.is_ok() as u8, 1);
        assert!(matches!(
            first.as_ref().err().or(second.as_ref().err()),
            Some(WorkStoreError::RequestConflict)
        ));
        let winner = first.ok().or(second.ok()).unwrap();
        assert_eq!(
            first_store
                .latest_roe_candidate(&id)
                .await
                .unwrap()
                .unwrap(),
            winner
        );
    }

    #[tokio::test]
    async fn approval_pins_transcript_and_publishes_exact_bytes() {
        let (home, store, id) = ready().await;
        let first = store.propose_roe_draft(&id, &draft()).await.unwrap();
        assert!(matches!(
            store.approve_roe(&id, &first.id, "wrong").await,
            Err(WorkStoreError::RequestConflict)
        ));
        let next = store
            .submit_intake_turn(&id, "next", "Exclude staging")
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            store.approve_roe(&id, &first.id, &first.sha256).await,
            Err(WorkStoreError::NeedsAttention)
        ));
        let claimed = store
            .claim_intake_turn(&id, "test-model")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(claimed.id, next.id);
        store
            .complete_intake_turn(&claimed, "Understood")
            .await
            .unwrap();
        assert!(matches!(
            store.approve_roe(&id, &first.id, &first.sha256).await,
            Err(WorkStoreError::NeedsAttention)
        ));
        let second = store.propose_roe_draft(&id, &draft()).await.unwrap();
        assert_eq!(second.context_turn_sequence, next.sequence);
        let approved = store
            .approve_roe(&id, &second.id, &second.sha256)
            .await
            .unwrap();
        assert_eq!(approved.context_turn_sequence, next.sequence);
        assert_eq!(approved.publication_state, "approved");
        assert_eq!(
            store
                .approve_roe(&id, &second.id, &second.sha256)
                .await
                .unwrap(),
            approved
        );
        assert_eq!(
            store.get(&id).await.unwrap().unwrap().state,
            WorkState::Approved
        );
        assert!(matches!(
            store.submit_intake_turn(&id, "late", "Change target").await,
            Err(WorkStoreError::NeedsAttention)
        ));
        assert_eq!(
            std::fs::read(
                home.path()
                    .join("workspace")
                    .join(id.as_str())
                    .join("plan/roe.json")
            )
            .unwrap(),
            second.document
        );
    }

    #[tokio::test]
    async fn occupied_roe_file_fails_closed() {
        let (home, store, id) = ready().await;
        let candidate = store.propose_roe_draft(&id, &draft()).await.unwrap();
        let plan = home.path().join("workspace").join(id.as_str()).join("plan");
        std::fs::create_dir(&plan).unwrap();
        std::fs::write(plan.join("roe.json"), b"foreign bytes").unwrap();
        assert!(
            store
                .approve_roe(&id, &candidate.id, &candidate.sha256)
                .await
                .is_err()
        );
        assert_eq!(
            store.get(&id).await.unwrap().unwrap().state,
            WorkState::NeedsAttention
        );
        assert_eq!(
            std::fs::read(plan.join("roe.json")).unwrap(),
            b"foreign bytes"
        );
    }
    #[tokio::test]
    async fn receipt_reconcile_rejects_changed_candidate_bytes() {
        let (_home, store, id) = ready().await;
        let candidate = store.propose_roe_draft(&id, &draft()).await.unwrap();
        store
            .approve_roe(&id, &candidate.id, &candidate.sha256)
            .await
            .unwrap();
        sqlx::query("UPDATE roe_candidates SET document = ? WHERE id = ?")
            .bind(b"changed".as_slice())
            .bind(&candidate.id)
            .execute(&store.pool)
            .await
            .unwrap();
        assert!(matches!(
            store.reconcile_roe_approval(&id).await,
            Err(WorkStoreError::NeedsAttention)
        ));
        assert_eq!(
            store.get(&id).await.unwrap().unwrap().state,
            WorkState::NeedsAttention
        );
    }
    #[tokio::test]
    async fn pending_receipt_recovers_missing_projection_after_reopen() {
        let (home, store, id) = ready().await;
        let candidate = store.propose_roe_draft(&id, &draft()).await.unwrap();
        let approved = store
            .approve_roe(&id, &candidate.id, &candidate.sha256)
            .await
            .unwrap();
        let roe = home
            .path()
            .join("workspace")
            .join(id.as_str())
            .join("plan/roe.json");
        std::fs::remove_file(&roe).unwrap();
        sqlx::query("UPDATE works SET state = 'approval_pending' WHERE id = ?")
            .bind(id.as_str())
            .execute(&store.pool)
            .await
            .unwrap();
        sqlx::query("UPDATE roe_approvals SET publication_state = 'pending' WHERE work_id = ?")
            .bind(id.as_str())
            .execute(&store.pool)
            .await
            .unwrap();
        drop(store);
        let reopened = WorkStore::open(home.path()).await.unwrap();
        let pending = reopened.roe_approval(&id).await.unwrap().unwrap();
        assert_eq!(pending.publication_state, "pending");
        assert!(!roe.exists());
        assert_eq!(
            reopened.get(&id).await.unwrap().unwrap().state,
            WorkState::ApprovalPending
        );
        assert_eq!(
            reopened.reconcile_roe_approval(&id).await.unwrap(),
            approved
        );
        assert_eq!(std::fs::read(roe).unwrap(), candidate.document);
        assert_eq!(
            reopened.get(&id).await.unwrap().unwrap().state,
            WorkState::Approved
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn symlinked_plan_directory_blocks_publication() {
        let (home, store, id) = ready().await;
        let candidate = store.propose_roe_draft(&id, &draft()).await.unwrap();
        let workspace = home.path().join("workspace").join(id.as_str());
        let outside = home.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, workspace.join("plan")).unwrap();
        assert!(
            store
                .approve_roe(&id, &candidate.id, &candidate.sha256)
                .await
                .is_err()
        );
        assert!(!outside.join("roe.json").exists());
        assert_eq!(
            store.get(&id).await.unwrap().unwrap().state,
            WorkState::NeedsAttention
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn fifo_projection_is_rejected_without_blocking() {
        if std::env::var_os("DECEPTICON_ROE_FIFO_CHILD").is_some() {
            let (home, store, id) = ready().await;
            let candidate = store.propose_roe_draft(&id, &draft()).await.unwrap();
            let plan = home.path().join("workspace").join(id.as_str()).join("plan");
            std::fs::create_dir(&plan).unwrap();
            let plan_fd = std::fs::File::open(&plan).unwrap();
            rustix::fs::mkfifoat(&plan_fd, "roe.json", rustix::fs::Mode::from_raw_mode(0o600))
                .unwrap();
            assert!(matches!(
                store
                    .approve_roe(&id, &candidate.id, &candidate.sha256)
                    .await,
                Err(WorkStoreError::NeedsAttention)
            ));
            assert_eq!(
                store.get(&id).await.unwrap().unwrap().state,
                WorkState::NeedsAttention
            );
            return;
        }

        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("fifo_projection_is_rejected_without_blocking")
            .env("DECEPTICON_ROE_FIFO_CHILD", "1")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                let output = child.wait_with_output().unwrap();
                let stdout = String::from_utf8_lossy(&output.stdout);
                let stderr = String::from_utf8_lossy(&output.stderr);
                assert!(status.success(), "child failed: {stdout}\n{stderr}");
                assert!(stdout.contains("1 passed"), "test was not run: {stdout}");
                break;
            }
            if std::time::Instant::now() >= deadline {
                child.kill().unwrap();
                let output = child.wait_with_output().unwrap();
                panic!(
                    "FIFO publication blocked: {}",
                    String::from_utf8_lossy(&output.stdout)
                );
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
}
