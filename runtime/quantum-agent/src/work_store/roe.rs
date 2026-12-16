use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use sqlx::Row;
use uuid::Uuid;

use super::{Result, WorkId, WorkStore, WorkStoreError};
use crate::engagement::scope::normalize_scope;
use crate::operator_api::roe_preflight::preflight_reviewed;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RoeCandidate {
    pub id: String,
    pub work_id: WorkId,
    pub version: i64,
    pub document: Vec<u8>,
    pub sha256: String,
    pub policy_sha256: String,
    pub source_turn_id: Option<String>,
    pub source_workflow_revision: Option<String>,
    pub context_turn_sequence: Option<i64>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RoeApproval {
    pub candidate_id: String,
    pub sha256: String,
    pub policy_sha256: String,
    pub publication_state: String,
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
    pub async fn roe_approval(&self, work_id: &WorkId) -> Result<Option<RoeApproval>> {
        let row = sqlx::query("SELECT a.candidate_id, a.document, a.sha256, a.policy_sha256, a.publication_state, c.document AS candidate_document, c.sha256 AS candidate_sha256, c.policy_sha256 AS candidate_policy_sha256, c.context_turn_sequence FROM roe_approvals a JOIN roe_candidates c ON c.id = a.candidate_id AND c.work_id = a.work_id WHERE a.work_id = ?")
            .bind(work_id.as_str()).fetch_optional(&self.pool).await?;
        let Some(row) = row else { return Ok(None) };
        let mut approval = RoeApproval {
            candidate_id: row.try_get("candidate_id")?,
            sha256: row.try_get("sha256")?,
            policy_sha256: row.try_get("policy_sha256")?,
            publication_state: row.try_get("publication_state")?,
        };
        if approval.publication_state != "approved" {
            return Ok(Some(approval));
        }
        let document: Vec<u8> = row.try_get("document")?;
        let candidate_document: Vec<u8> = row.try_get("candidate_document")?;
        let candidate_sha256: String = row.try_get("candidate_sha256")?;
        let candidate_policy_sha256: String = row.try_get("candidate_policy_sha256")?;
        let context_sequence: Option<i64> = row.try_get("context_turn_sequence")?;
        let latest_turn: Option<(i64, String)> = sqlx::query_as("SELECT sequence, state FROM intake_turns WHERE work_id = ? ORDER BY sequence DESC LIMIT 1")
            .bind(work_id.as_str()).fetch_optional(&self.pool).await?;
        let valid = document == candidate_document
            && approval.sha256 == candidate_sha256
            && approval.policy_sha256 == candidate_policy_sha256
            && format!("{:x}", Sha256::digest(&document)) == approval.sha256
            && matches!((context_sequence, latest_turn), (Some(bound), Some((latest, state))) if bound == latest && state == "completed")
            && self.verify_approved_roe(work_id, &document).await.is_ok()
            && preflight_reviewed(&document, work_id.as_str())
                .await
                .is_ok_and(|checked| {
                    checked.sha256 == approval.sha256
                        && checked.policy_sha256 == approval.policy_sha256
                });
        if !valid {
            approval.publication_state = "needs_attention".into();
        }
        Ok(Some(approval))
    }

    async fn mark_roe_attention(&self, work_id: &WorkId) -> Result<()> {
        sqlx::query(
            "UPDATE roe_approvals SET publication_state = 'needs_attention' WHERE work_id = ?",
        )
        .bind(work_id.as_str())
        .execute(&self.pool)
        .await?;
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
            sqlx::query("INSERT INTO roe_approvals (work_id, candidate_id, document, sha256, policy_sha256, approved_at, operator_id, publication_state) VALUES (?, ?, ?, ?, ?, ?, ?, 'pending')")
                .bind(work_id.as_str()).bind(&id).bind(&document).bind(&sha256).bind(&policy_sha256)
                .bind(chrono::Utc::now().to_rfc3339()).bind(profile).execute(&mut *transaction).await?;
        }
        transaction.commit().await?;
        self.reconcile_roe_approval(work_id).await
    }

    pub async fn reconcile_roe_approval(&self, work_id: &WorkId) -> Result<RoeApproval> {
        let row = sqlx::query("SELECT a.candidate_id, a.document, a.sha256, a.policy_sha256, a.publication_state, c.context_turn_sequence FROM roe_approvals a JOIN roe_candidates c ON c.id = a.candidate_id WHERE a.work_id = ?")
            .bind(work_id.as_str()).fetch_optional(&self.pool).await?.ok_or(WorkStoreError::NeedsAttention)?;
        let approval = RoeApproval {
            candidate_id: row.try_get("candidate_id")?,
            sha256: row.try_get("sha256")?,
            policy_sha256: row.try_get("policy_sha256")?,
            publication_state: row.try_get("publication_state")?,
        };
        let document: Vec<u8> = row.try_get("document")?;
        let context_sequence: Option<i64> = row.try_get("context_turn_sequence")?;
        let latest_turn: Option<(i64, String)> = sqlx::query_as("SELECT sequence, state FROM intake_turns WHERE work_id = ? ORDER BY sequence DESC LIMIT 1")
            .bind(work_id.as_str()).fetch_optional(&self.pool).await?;
        if !matches!((context_sequence, latest_turn), (Some(bound), Some((latest, state))) if bound == latest && state == "completed")
        {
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
        sqlx::query("UPDATE roe_approvals SET publication_state = 'approved' WHERE work_id = ?")
            .bind(work_id.as_str())
            .execute(&self.pool)
            .await?;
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
        let checked = preflight_reviewed(document, work_id.as_str())
            .await
            .map_err(WorkStoreError::InvalidProposal)?;
        let mut transaction = self.pool.begin().await?;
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
            document: document.to_vec(),
            sha256: checked.sha256,
            policy_sha256: checked.policy_sha256,
            source_turn_id: source_turn_id.map(str::to_owned),
            source_workflow_revision,
            context_turn_sequence: Some(context_turn_sequence),
        })
    }

    pub async fn latest_roe_candidate(&self, work_id: &WorkId) -> Result<Option<RoeCandidate>> {
        let row = sqlx::query("SELECT id, version, document, sha256, policy_sha256, source_turn_id, source_workflow_revision, context_turn_sequence FROM roe_candidates WHERE work_id = ? ORDER BY version DESC LIMIT 1")
            .bind(work_id.as_str()).fetch_optional(&self.pool).await?;
        row.map(|row| {
            Ok(RoeCandidate {
                id: row.try_get("id")?,
                work_id: work_id.clone(),
                version: row.try_get("version")?,
                document: row.try_get("document")?,
                sha256: row.try_get("sha256")?,
                policy_sha256: row.try_get("policy_sha256")?,
                source_turn_id: row.try_get("source_turn_id")?,
                source_workflow_revision: row.try_get("source_workflow_revision")?,
                context_turn_sequence: row.try_get("context_turn_sequence")?,
            })
        })
        .transpose()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn operator_edit_wins_over_delayed_model_suggestion() {
        let home = tempfile::tempdir().unwrap();
        let store = WorkStore::open(home.path()).await.unwrap();
        let work = store
            .create_from_first_message("suggestion", "Assess example.test")
            .await
            .unwrap();
        store.provision(&work.id).await.unwrap();
        let turn = store
            .claim_intake_turn(&work.id, "test-model")
            .await
            .unwrap()
            .unwrap();
        store
            .complete_intake_turn(&turn, "I can prepare a draft.")
            .await
            .unwrap();
        let mut draft = ScopeDraft {
            client: "Synthetic client".into(),
            authorization_reference: "Synthetic reference".into(),
            start_date: "2026-12-15".into(),
            end_date: "2026-12-15".into(),
            testing_window: "PST daytime".into(),
            engagement_type: "external".into(),
            in_scope: vec!["example.test".into()],
            out_of_scope: vec![],
            authorized_windows: vec![[
                "2026-12-15T09:00:00-08:00".into(),
                "2026-12-15T17:00:00-08:00".into(),
            ]],
            prohibited_actions: vec![],
            permitted_actions: vec![],
        };
        let suggested = store
            .propose_roe_suggestion(&work.id, &turn.id, None, &draft)
            .await
            .unwrap();
        assert_eq!(suggested.source_turn_id.as_deref(), Some(turn.id.as_str()));
        assert_eq!(
            suggested.source_workflow_revision.as_deref(),
            Some("intake-v1")
        );
        store
            .submit_intake_turn(&work.id, "later", "Exclude staging")
            .await
            .unwrap();
        let later = store
            .claim_intake_turn(&work.id, "test-model")
            .await
            .unwrap()
            .unwrap();
        store
            .complete_intake_turn(&later, "What else is excluded?")
            .await
            .unwrap();
        assert!(matches!(
            store
                .propose_roe_suggestion(&work.id, &turn.id, Some(&suggested.id), &draft)
                .await,
            Err(WorkStoreError::NeedsAttention)
        ));
        draft.authorization_reference = "Operator corrected reference".into();
        let edited = store.propose_roe_draft(&work.id, &draft).await.unwrap();
        assert!(edited.source_turn_id.is_none());
        assert!(matches!(
            store
                .propose_roe_suggestion(&work.id, &turn.id, Some(&suggested.id), &draft)
                .await,
            Err(WorkStoreError::RequestConflict)
        ));
        assert_eq!(
            store.latest_roe_candidate(&work.id).await.unwrap(),
            Some(edited)
        );
    }

    #[tokio::test]
    async fn edited_draft_produces_new_candidate_and_digest() {
        let home = tempfile::tempdir().unwrap();
        let store = WorkStore::open(home.path()).await.unwrap();
        let work = store
            .create_from_first_message("draft-one", "Assess example.test")
            .await
            .unwrap();
        store.provision(&work.id).await.unwrap();
        let mut draft = ScopeDraft {
            client: "Synthetic client".into(),
            authorization_reference: "Synthetic approval reference".into(),
            start_date: "2026-12-15".into(),
            end_date: "2026-12-22".into(),
            testing_window: "UTC window in machine policy".into(),
            engagement_type: "external".into(),
            in_scope: vec!["https://EXAMPLE.TEST/path".into(), "example.test".into()],
            out_of_scope: vec![],
            authorized_windows: vec![[
                "2026-12-15T00:00:00Z".into(),
                "2026-12-22T00:00:00Z".into(),
            ]],
            prohibited_actions: vec![],
            permitted_actions: vec![],
        };
        assert!(matches!(
            store.propose_roe_draft(&work.id, &draft).await,
            Err(WorkStoreError::NeedsAttention)
        ));
        let first_turn = store
            .claim_intake_turn(&work.id, "test-model")
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            store.propose_roe_draft(&work.id, &draft).await,
            Err(WorkStoreError::NeedsAttention)
        ));
        store
            .complete_intake_turn(&first_turn, "Scope reviewed.")
            .await
            .unwrap();
        let first = store.propose_roe_draft(&work.id, &draft).await.unwrap();
        let preview: serde_json::Value = serde_json::from_slice(&first.document).unwrap();
        assert_eq!(
            preview["machine_enforcement"]["in_scope"],
            json!(["example.test"])
        );
        draft.authorization_reference = "Changed reference".into();
        let second = store.propose_roe_draft(&work.id, &draft).await.unwrap();
        assert_eq!(second.version, first.version + 1);
        assert_ne!(second.sha256, first.sha256);
        assert_eq!(
            store.latest_roe_candidate(&work.id).await.unwrap(),
            Some(second.clone())
        );
        let next_turn = store
            .submit_intake_turn(&work.id, "changed-scope", "Exclude staging.example.test")
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            store
                .approve_roe(&work.id, &second.id, &second.sha256)
                .await,
            Err(WorkStoreError::NeedsAttention)
        ));
        let claimed = store
            .claim_intake_turn(&work.id, "test-model")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(claimed.id, next_turn.id);
        store
            .complete_intake_turn(&claimed, "I will add the exclusion.")
            .await
            .unwrap();
        assert!(matches!(
            store
                .approve_roe(&work.id, &second.id, &second.sha256)
                .await,
            Err(WorkStoreError::NeedsAttention)
        ));
        draft.out_of_scope.push("staging.example.test".into());
        let third = store.propose_roe_draft(&work.id, &draft).await.unwrap();
        assert_eq!(third.version, second.version + 1);
        assert!(store.admission_snapshot(&work.id).await.is_err());
        let inside = chrono::DateTime::parse_from_rfc3339("2026-12-15T18:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        assert!(store.admission_window_at(&work.id, inside).await.is_err());
        assert!(store.admission_snapshot(&WorkId::new()).await.is_err());
        let latest = store.latest_roe_candidate(&work.id).await.unwrap().unwrap();
        assert_eq!(store.roe_approval(&work.id).await.unwrap(), None);
        assert!(matches!(
            store.approve_roe(&work.id, &first.id, &first.sha256).await,
            Err(WorkStoreError::RequestConflict)
        ));
        let approved = store
            .approve_roe(&work.id, &latest.id, &latest.sha256)
            .await
            .unwrap();
        assert_eq!(approved.publication_state, "approved");
        let snapshot = store.admission_snapshot(&work.id).await.unwrap();
        assert_eq!(snapshot.work_id, work.id);
        assert_eq!(snapshot.candidate_id, latest.id);
        assert_eq!(snapshot.roe_sha256, latest.sha256);
        assert_eq!(snapshot.policy_sha256, latest.policy_sha256);
        assert_eq!(snapshot.context_turn_sequence, next_turn.sequence);
        let observation = store.admission_window_at(&work.id, inside).await.unwrap();
        assert_eq!(observation.snapshot, snapshot);
        let identity = store.sandbox_identity_at(&work.id, inside).await.unwrap();
        let suffix = work.id.as_str().strip_prefix("work-").unwrap();
        assert_eq!(identity.window, observation);
        assert_eq!(identity.openshell_workspace, format!("dcptw-{suffix}"));
        assert_eq!(identity.sandbox_name, format!("dcpt-{suffix}"));
        assert!(uuid::Uuid::parse_str(&identity.owner_nonce).is_ok());
        assert_eq!(
            observation.valid_until.to_rfc3339(),
            "2026-12-22T00:00:00+00:00"
        );
        assert!(
            store
                .admission_window_at(&work.id, observation.valid_until)
                .await
                .is_err()
        );
        #[cfg(unix)]
        {
            let roe = snapshot.canonical_workspace.join("plan/roe.json");
            std::fs::write(&roe, b"tampered").unwrap();
            assert!(store.admission_snapshot(&work.id).await.is_err());
            std::fs::write(&roe, &latest.document).unwrap();
            assert_eq!(store.admission_snapshot(&work.id).await.unwrap(), snapshot);
            let original = snapshot.canonical_workspace.join("plan/roe.original");
            std::fs::rename(&roe, &original).unwrap();
            std::os::unix::fs::symlink(&original, &roe).unwrap();
            assert!(store.admission_snapshot(&work.id).await.is_err());
            std::fs::remove_file(&roe).unwrap();
            std::fs::rename(&original, &roe).unwrap();
        }
        assert_eq!(
            store.roe_approval(&work.id).await.unwrap(),
            Some(approved.clone())
        );
        let published_path = home
            .path()
            .join("workspace")
            .join(work.id.as_str())
            .join("plan/roe.json");
        std::fs::write(&published_path, b"altered scope").unwrap();
        assert_eq!(
            store
                .roe_approval(&work.id)
                .await
                .unwrap()
                .unwrap()
                .publication_state,
            "needs_attention"
        );
        let state_before = store.get(&work.id).await.unwrap().unwrap().state;
        std::fs::remove_file(&published_path).unwrap();
        assert_eq!(
            store
                .roe_approval(&work.id)
                .await
                .unwrap()
                .unwrap()
                .publication_state,
            "needs_attention"
        );
        assert!(!published_path.exists());
        assert_eq!(
            store.get(&work.id).await.unwrap().unwrap().state,
            state_before
        );
        std::fs::write(&published_path, &latest.document).unwrap();
        let workspace_parent = home.path().join("workspace");
        let detached_parent = home.path().join("workspace-detached");
        std::fs::rename(&workspace_parent, &detached_parent).unwrap();
        assert_eq!(
            store
                .roe_approval(&work.id)
                .await
                .unwrap()
                .unwrap()
                .publication_state,
            "needs_attention"
        );
        assert!(!workspace_parent.exists());
        assert_eq!(
            store.get(&work.id).await.unwrap().unwrap().state,
            state_before
        );
        std::fs::rename(&detached_parent, &workspace_parent).unwrap();
        assert_eq!(
            std::fs::read(
                home.path()
                    .join("workspace")
                    .join(work.id.as_str())
                    .join("plan/roe.json")
            )
            .unwrap(),
            latest.document
        );
        assert_eq!(
            store
                .approve_roe(&work.id, &latest.id, &latest.sha256)
                .await
                .unwrap(),
            approved
        );
        let operator: String =
            sqlx::query_scalar("SELECT operator_id FROM roe_approvals WHERE work_id = ?")
                .bind(work.id.as_str())
                .fetch_one(&store.pool)
                .await
                .unwrap();
        assert_eq!(operator, operator_identity(home.path()).unwrap());
        assert!(matches!(
            store
                .submit_intake_turn(&work.id, "after-approval", "Change targets")
                .await,
            Err(WorkStoreError::NeedsAttention)
        ));
        assert_eq!(
            store.reconcile_roe_approval(&work.id).await.unwrap(),
            approved
        );
        assert_eq!(
            store
                .submit_intake_turn(&work.id, "changed-scope", "Exclude staging.example.test")
                .await
                .unwrap()
                .unwrap()
                .id,
            next_turn.id
        );
        assert!(store.propose_roe_draft(&work.id, &draft).await.is_err());
        sqlx::query("UPDATE roe_approvals SET policy_sha256 = 'stale' WHERE work_id = ?")
            .bind(work.id.as_str())
            .execute(&store.pool)
            .await
            .unwrap();
        assert!(store.admission_snapshot(&work.id).await.is_err());
        assert!(store.reconcile_roe_approval(&work.id).await.is_err());
        let after_drift: String =
            sqlx::query_scalar("SELECT publication_state FROM roe_approvals WHERE work_id = ?")
                .bind(work.id.as_str())
                .fetch_one(&store.pool)
                .await
                .unwrap();
        assert_eq!(after_drift, "needs_attention");

        let other = store
            .create_from_first_message("draft-two", "Assess another target")
            .await
            .unwrap();
        store.provision(&other.id).await.unwrap();
        let other_turn = store
            .claim_intake_turn(&other.id, "test-model")
            .await
            .unwrap()
            .unwrap();
        store
            .complete_intake_turn(&other_turn, "Scope reviewed.")
            .await
            .unwrap();
        let candidate = store.propose_roe_draft(&other.id, &draft).await.unwrap();
        let occupied = home
            .path()
            .join("workspace")
            .join(other.id.as_str())
            .join("plan/roe.json");
        std::fs::create_dir_all(occupied.parent().unwrap()).unwrap();
        std::fs::write(&occupied, b"unapproved bytes").unwrap();
        assert!(
            store
                .approve_roe(&other.id, &candidate.id, &candidate.sha256)
                .await
                .is_err()
        );
        assert_eq!(std::fs::read(&occupied).unwrap(), b"unapproved bytes");
        let state: String =
            sqlx::query_scalar("SELECT publication_state FROM roe_approvals WHERE work_id = ?")
                .bind(other.id.as_str())
                .fetch_one(&store.pool)
                .await
                .unwrap();
        assert_eq!(state, "needs_attention");
    }
}
