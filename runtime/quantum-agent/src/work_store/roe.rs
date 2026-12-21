use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{Connection, Row};
use uuid::Uuid;

use super::provisioning::prepare_work_paths;
use super::{Result, WorkId, WorkStore, WorkStoreError};
use crate::engagement::scope::normalize_scope;
use crate::operator_api::preflight_reviewed;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RoeCandidate {
    pub id: String,
    pub work_id: WorkId,
    pub version: i64,
    pub turn_id: String,
    pub turn_sequence: i64,
    pub document: Vec<u8>,
    pub document_sha256: String,
    pub policy_sha256: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ExpectedTurn {
    pub id: String,
    pub sequence: i64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ExpectedCandidate {
    pub id: String,
    pub version: i64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalPreview {
    pub candidate_id: String,
    pub candidate_version: i64,
    pub turn_id: String,
    pub turn_sequence: i64,
    pub document_sha256: String,
    pub policy_sha256: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RoeApproval {
    pub preview: ApprovalPreview,
    pub publication_state: String,
    pub operator_id: String,
    pub operator_action_id: String,
    pub approved_at: String,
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
        serde_json::to_vec(&json!({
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
        }))
        .map_err(|_| WorkStoreError::InvalidInput("cannot encode RoE draft"))
    }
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

fn canonical_action_id(value: &str) -> Result<&str> {
    let parsed = Uuid::parse_str(value)
        .map_err(|_| WorkStoreError::InvalidInput("invalid operator action ID"))?;
    if parsed.to_string() != value {
        return Err(WorkStoreError::InvalidInput("invalid operator action ID"));
    }
    Ok(value)
}

fn candidate_from_row(row: &sqlx::sqlite::SqliteRow, work_id: &WorkId) -> Result<RoeCandidate> {
    Ok(RoeCandidate {
        id: row.try_get("id")?,
        work_id: work_id.clone(),
        version: row.try_get("version")?,
        turn_id: row.try_get("turn_id")?,
        turn_sequence: row.try_get("turn_sequence")?,
        document: row.try_get("document")?,
        document_sha256: row.try_get("document_sha256")?,
        policy_sha256: row.try_get("policy_sha256")?,
    })
}

impl WorkStore {
    pub async fn propose_roe_draft(
        &self,
        work_id: &WorkId,
        scope: &ScopeDraft,
        expected_turn: &ExpectedTurn,
        expected_candidate: Option<&ExpectedCandidate>,
    ) -> Result<RoeCandidate> {
        let document = scope.document(work_id)?;
        let checked = preflight_reviewed(&document, work_id.as_str())
            .await
            .map_err(WorkStoreError::InvalidProposal)?;
        let mut connection = self.pool.acquire().await?;
        let mut transaction = (*connection).begin_with("BEGIN IMMEDIATE").await?;
        let state: Option<String> = sqlx::query_scalar("SELECT state FROM works WHERE id = ?")
            .bind(work_id.as_str())
            .fetch_optional(&mut *transaction)
            .await?;
        if state.as_deref() != Some("interviewing") {
            return Err(WorkStoreError::NeedsAttention);
        }
        let latest_turn: Option<(String, i64, String)> = sqlx::query_as(
            "SELECT id, sequence, state FROM intake_turns WHERE work_id = ? \
             ORDER BY sequence DESC LIMIT 1",
        )
        .bind(work_id.as_str())
        .fetch_optional(&mut *transaction)
        .await?;
        if !matches!(latest_turn, Some((ref id, sequence, ref state)) if id == &expected_turn.id && sequence == expected_turn.sequence && state == "completed")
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
        let latest_candidate: Option<(String, i64)> = sqlx::query_as(
            "SELECT id, version FROM roe_candidates WHERE work_id = ? ORDER BY version DESC LIMIT 1",
        )
        .bind(work_id.as_str())
        .fetch_optional(&mut *transaction)
        .await?;
        if latest_candidate
            .as_ref()
            .map(|(id, version)| (id.as_str(), *version))
            != expected_candidate.map(|candidate| (candidate.id.as_str(), candidate.version))
        {
            return Err(WorkStoreError::RequestConflict);
        }
        let approved: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM roe_approvals WHERE work_id = ?")
                .bind(work_id.as_str())
                .fetch_one(&mut *transaction)
                .await?;
        if approved != 0 {
            return Err(WorkStoreError::NeedsAttention);
        }
        let version = latest_candidate.map_or(1, |(_, version)| version + 1);
        let id = Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO roe_candidates \
             (id, work_id, version, turn_id, turn_sequence, document, document_sha256, policy_sha256, created_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&id)
        .bind(work_id.as_str())
        .bind(version)
        .bind(&expected_turn.id)
        .bind(expected_turn.sequence)
        .bind(&document)
        .bind(&checked.sha256)
        .bind(&checked.policy_sha256)
        .bind(chrono::Utc::now().to_rfc3339())
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
        Ok(RoeCandidate {
            id,
            work_id: work_id.clone(),
            version,
            turn_id: expected_turn.id.clone(),
            turn_sequence: expected_turn.sequence,
            document,
            document_sha256: checked.sha256,
            policy_sha256: checked.policy_sha256,
        })
    }

    pub async fn latest_roe_candidate(&self, work_id: &WorkId) -> Result<Option<RoeCandidate>> {
        let row = sqlx::query(
            "SELECT id, version, turn_id, turn_sequence, document, document_sha256, policy_sha256 \
             FROM roe_candidates WHERE work_id = ? ORDER BY version DESC LIMIT 1",
        )
        .bind(work_id.as_str())
        .fetch_optional(&self.pool)
        .await?;
        row.map(|row| candidate_from_row(&row, work_id)).transpose()
    }

    /// Read immutable approval evidence and mutable publication status without
    /// reconciling the filesystem or changing any state.
    pub async fn roe_approval(&self, work_id: &WorkId) -> Result<Option<RoeApproval>> {
        let row = sqlx::query(
            "SELECT a.candidate_id, a.candidate_version, a.turn_id, a.turn_sequence, \
             a.document_sha256, a.policy_sha256, a.operator_id, a.operator_action_id, \
             a.approved_at, p.state AS publication_state \
             FROM roe_approvals a JOIN roe_publications p USING (work_id) WHERE a.work_id = ?",
        )
        .bind(work_id.as_str())
        .fetch_optional(&self.pool)
        .await?;
        row.map(|row| {
            Ok(RoeApproval {
                preview: ApprovalPreview {
                    candidate_id: row.try_get("candidate_id")?,
                    candidate_version: row.try_get("candidate_version")?,
                    turn_id: row.try_get("turn_id")?,
                    turn_sequence: row.try_get("turn_sequence")?,
                    document_sha256: row.try_get("document_sha256")?,
                    policy_sha256: row.try_get("policy_sha256")?,
                },
                publication_state: row.try_get("publication_state")?,
                operator_id: row.try_get("operator_id")?,
                operator_action_id: row.try_get("operator_action_id")?,
                approved_at: row.try_get("approved_at")?,
            })
        })
        .transpose()
    }

    pub async fn approve_roe(
        &self,
        work_id: &WorkId,
        preview: &ApprovalPreview,
        operator_action_id: &str,
    ) -> Result<RoeApproval> {
        canonical_action_id(operator_action_id)?;
        let operator_id = operator_identity(&self.home)?;
        let approval_exists: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM roe_approvals WHERE work_id = ?)")
                .bind(work_id.as_str())
                .fetch_one(&self.pool)
                .await?;
        let checked = if approval_exists {
            None
        } else {
            let row = sqlx::query(
                "SELECT version, turn_id, turn_sequence, document, document_sha256, policy_sha256 \
                 FROM roe_candidates WHERE work_id = ? AND id = ?",
            )
            .bind(work_id.as_str())
            .bind(&preview.candidate_id)
            .fetch_optional(&self.pool)
            .await?
            .ok_or(WorkStoreError::RequestConflict)?;
            let stored = ApprovalPreview {
                candidate_id: preview.candidate_id.clone(),
                candidate_version: row.try_get("version")?,
                turn_id: row.try_get("turn_id")?,
                turn_sequence: row.try_get("turn_sequence")?,
                document_sha256: row.try_get("document_sha256")?,
                policy_sha256: row.try_get("policy_sha256")?,
            };
            if &stored != preview {
                return Err(WorkStoreError::RequestConflict);
            }
            let document: Vec<u8> = row.try_get("document")?;
            let checked = preflight_reviewed(&document, work_id.as_str())
                .await
                .map_err(WorkStoreError::InvalidProposal)?;
            if checked.sha256 != preview.document_sha256
                || checked.policy_sha256 != preview.policy_sha256
            {
                return Err(WorkStoreError::RequestConflict);
            }
            Some(checked)
        };
        let mut connection = self.pool.acquire().await?;
        let mut transaction = (*connection).begin_with("BEGIN IMMEDIATE").await?;
        let existing: Option<(String, String)> = sqlx::query_as(
            "SELECT candidate_id, operator_action_id FROM roe_approvals WHERE work_id = ?",
        )
        .bind(work_id.as_str())
        .fetch_optional(&mut *transaction)
        .await?;
        if let Some((candidate_id, action_id)) = existing {
            if candidate_id != preview.candidate_id || action_id != operator_action_id {
                return Err(WorkStoreError::RequestConflict);
            }
            let exact: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM roe_approvals WHERE work_id = ? AND candidate_id = ? \
                 AND candidate_version = ? AND turn_id = ? AND turn_sequence = ? \
                 AND document_sha256 = ? AND policy_sha256 = ? AND operator_id = ?",
            )
            .bind(work_id.as_str())
            .bind(&preview.candidate_id)
            .bind(preview.candidate_version)
            .bind(&preview.turn_id)
            .bind(preview.turn_sequence)
            .bind(&preview.document_sha256)
            .bind(&preview.policy_sha256)
            .bind(&operator_id)
            .fetch_one(&mut *transaction)
            .await?;
            if exact != 1 {
                return Err(WorkStoreError::RequestConflict);
            }
            transaction.commit().await?;
            drop(connection);
            return self.reconcile_roe_approval(work_id).await;
        }
        let action_owner: Option<String> =
            sqlx::query_scalar("SELECT work_id FROM roe_approvals WHERE operator_action_id = ?")
                .bind(operator_action_id)
                .fetch_optional(&mut *transaction)
                .await?;
        if action_owner.is_some() {
            return Err(WorkStoreError::RequestConflict);
        }
        let state: Option<String> = sqlx::query_scalar("SELECT state FROM works WHERE id = ?")
            .bind(work_id.as_str())
            .fetch_optional(&mut *transaction)
            .await?;
        if state.as_deref() != Some("interviewing") {
            return Err(WorkStoreError::NeedsAttention);
        }
        let row = sqlx::query(
            "SELECT id, version, turn_id, turn_sequence, document, document_sha256, policy_sha256 \
             FROM roe_candidates WHERE work_id = ? ORDER BY version DESC LIMIT 1",
        )
        .bind(work_id.as_str())
        .fetch_optional(&mut *transaction)
        .await?
        .ok_or(WorkStoreError::RequestConflict)?;
        let stored = ApprovalPreview {
            candidate_id: row.try_get("id")?,
            candidate_version: row.try_get("version")?,
            turn_id: row.try_get("turn_id")?,
            turn_sequence: row.try_get("turn_sequence")?,
            document_sha256: row.try_get("document_sha256")?,
            policy_sha256: row.try_get("policy_sha256")?,
        };
        if &stored != preview {
            return Err(WorkStoreError::RequestConflict);
        }
        let document: Vec<u8> = row.try_get("document")?;
        let checked = checked.ok_or(WorkStoreError::NeedsAttention)?;
        if checked.sha256 != preview.document_sha256
            || checked.policy_sha256 != preview.policy_sha256
        {
            return Err(WorkStoreError::RequestConflict);
        }
        let context: Option<(String, i64, String)> = sqlx::query_as(
            "SELECT id, sequence, state FROM intake_turns WHERE work_id = ? \
             ORDER BY sequence DESC LIMIT 1",
        )
        .bind(work_id.as_str())
        .fetch_optional(&mut *transaction)
        .await?;
        if !matches!(context, Some((ref id, sequence, ref state)) if id == &preview.turn_id && sequence == preview.turn_sequence && state == "completed")
        {
            return Err(WorkStoreError::RequestConflict);
        }
        let now = chrono::Utc::now().to_rfc3339();
        sqlx::query(
            "INSERT INTO roe_approvals \
             (work_id, candidate_id, candidate_version, turn_id, turn_sequence, document, \
              document_sha256, policy_sha256, approved_at, operator_id, operator_action_id) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(work_id.as_str())
        .bind(&preview.candidate_id)
        .bind(preview.candidate_version)
        .bind(&preview.turn_id)
        .bind(preview.turn_sequence)
        .bind(&document)
        .bind(&preview.document_sha256)
        .bind(&preview.policy_sha256)
        .bind(&now)
        .bind(&operator_id)
        .bind(operator_action_id)
        .execute(&mut *transaction)
        .await?;
        sqlx::query(
            "INSERT INTO roe_publications (work_id, state, updated_at) VALUES (?, 'pending', ?)",
        )
        .bind(work_id.as_str())
        .bind(&now)
        .execute(&mut *transaction)
        .await?;
        let changed = sqlx::query(
            "UPDATE works SET state = 'approval_pending' WHERE id = ? AND state = 'interviewing'",
        )
        .bind(work_id.as_str())
        .execute(&mut *transaction)
        .await?
        .rows_affected();
        if changed != 1 {
            return Err(WorkStoreError::RequestConflict);
        }
        transaction.commit().await?;
        drop(connection);
        self.reconcile_roe_approval(work_id).await
    }

    async fn mark_publication_attention(&self, work_id: &WorkId) -> Result<()> {
        let mut transaction = self.pool.begin().await?;
        let now = chrono::Utc::now().to_rfc3339();
        sqlx::query("UPDATE roe_publications SET state = 'needs_attention', updated_at = ? WHERE work_id = ?")
            .bind(now)
            .bind(work_id.as_str())
            .execute(&mut *transaction)
            .await?;
        sqlx::query("UPDATE works SET state = 'needs_attention' WHERE id = ? AND state IN ('approval_pending', 'approved', 'needs_attention')")
            .bind(work_id.as_str())
            .execute(&mut *transaction)
            .await?;
        transaction.commit().await?;
        Ok(())
    }

    async fn publish_approved_roe(&self, work_id: &WorkId, document: &[u8]) -> Result<()> {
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
        held.publish_roe(&paths, document)?;
        held.recheck(&self.home, &paths, work_id, &nonce)
    }

    async fn reconcile_roe_approval(&self, work_id: &WorkId) -> Result<RoeApproval> {
        let row = sqlx::query(
            "SELECT a.document, a.candidate_id, a.candidate_version, a.turn_id, a.turn_sequence, \
             a.document_sha256, a.policy_sha256, c.document AS candidate_document, \
             c.version AS stored_version, c.turn_id AS stored_turn_id, \
             c.turn_sequence AS stored_turn_sequence, c.document_sha256 AS stored_document_sha256, \
             c.policy_sha256 AS stored_policy_sha256 \
             FROM roe_approvals a JOIN roe_candidates c \
             ON c.id = a.candidate_id AND c.work_id = a.work_id WHERE a.work_id = ?",
        )
        .bind(work_id.as_str())
        .fetch_optional(&self.pool)
        .await?
        .ok_or(WorkStoreError::NeedsAttention)?;
        let document: Vec<u8> = row.try_get("document")?;
        let immutable_matches = document == row.try_get::<Vec<u8>, _>("candidate_document")?
            && row.try_get::<i64, _>("candidate_version")?
                == row.try_get::<i64, _>("stored_version")?
            && row.try_get::<String, _>("turn_id")?
                == row.try_get::<String, _>("stored_turn_id")?
            && row.try_get::<i64, _>("turn_sequence")?
                == row.try_get::<i64, _>("stored_turn_sequence")?
            && row.try_get::<String, _>("document_sha256")?
                == row.try_get::<String, _>("stored_document_sha256")?
            && row.try_get::<String, _>("policy_sha256")?
                == row.try_get::<String, _>("stored_policy_sha256")?;
        if !immutable_matches {
            self.mark_publication_attention(work_id).await?;
            return Err(WorkStoreError::NeedsAttention);
        }
        if self.publish_approved_roe(work_id, &document).await.is_err() {
            self.mark_publication_attention(work_id).await?;
            return Err(WorkStoreError::NeedsAttention);
        }
        let mut transaction = self.pool.begin().await?;
        let now = chrono::Utc::now().to_rfc3339();
        sqlx::query(
            "UPDATE roe_publications SET state = 'approved', updated_at = ? WHERE work_id = ?",
        )
        .bind(now)
        .bind(work_id.as_str())
        .execute(&mut *transaction)
        .await?;
        sqlx::query("UPDATE works SET state = 'approved' WHERE id = ? AND state IN ('approval_pending', 'approved', 'needs_attention')")
            .bind(work_id.as_str())
            .execute(&mut *transaction)
            .await?;
        transaction.commit().await?;
        self.roe_approval(work_id)
            .await?
            .ok_or(WorkStoreError::NeedsAttention)
    }
}
