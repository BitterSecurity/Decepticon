use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::Row;
use uuid::Uuid;

use super::{Result, WorkId, WorkStore, WorkStoreError};
use crate::operator_api::roe_preflight::preflight_reviewed;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RoeCandidate {
    pub id: String,
    pub work_id: WorkId,
    pub version: i64,
    pub document: Vec<u8>,
    pub sha256: String,
    pub policy_sha256: String,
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
            "in_scope": entries(&self.in_scope),
            "out_of_scope": entries(&self.out_of_scope),
            "prohibited_actions": self.prohibited_actions,
            "permitted_actions": self.permitted_actions,
            "machine_enforcement": {
                "in_scope": self.in_scope,
                "out_of_scope": self.out_of_scope,
                "authorized_windows": self.authorized_windows,
            }
        });
        serde_json::to_vec(&document)
            .map_err(|_| WorkStoreError::InvalidInput("cannot encode RoE draft"))
    }
}

impl WorkStore {
    pub async fn propose_roe_draft(
        &self,
        work_id: &WorkId,
        draft: &ScopeDraft,
    ) -> Result<RoeCandidate> {
        let document = draft.document(work_id)?;
        self.propose_roe(work_id, &document).await
    }
    /// An untrusted model suggestion or operator edit becomes a candidate only
    /// after strict reviewed-document preflight. It never grants authority.
    pub async fn propose_roe(&self, work_id: &WorkId, document: &[u8]) -> Result<RoeCandidate> {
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
        let version: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(version), 0) + 1 FROM roe_candidates WHERE work_id = ?",
        )
        .bind(work_id.as_str())
        .fetch_one(&mut *transaction)
        .await?;
        let id = Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO roe_candidates (id, work_id, version, document, sha256, policy_sha256, created_at) VALUES (?, ?, ?, ?, ?, ?, ?)")
            .bind(&id).bind(work_id.as_str()).bind(version).bind(document)
            .bind(&checked.sha256).bind(&checked.policy_sha256)
            .bind(chrono::Utc::now().to_rfc3339()).execute(&mut *transaction).await?;
        transaction.commit().await?;
        Ok(RoeCandidate {
            id,
            work_id: work_id.clone(),
            version,
            document: document.to_vec(),
            sha256: checked.sha256,
            policy_sha256: checked.policy_sha256,
        })
    }

    pub async fn latest_roe_candidate(&self, work_id: &WorkId) -> Result<Option<RoeCandidate>> {
        let row = sqlx::query("SELECT id, version, document, sha256, policy_sha256 FROM roe_candidates WHERE work_id = ? ORDER BY version DESC LIMIT 1")
            .bind(work_id.as_str()).fetch_optional(&self.pool).await?;
        row.map(|row| {
            Ok(RoeCandidate {
                id: row.try_get("id")?,
                work_id: work_id.clone(),
                version: row.try_get("version")?,
                document: row.try_get("document")?,
                sha256: row.try_get("sha256")?,
                policy_sha256: row.try_get("policy_sha256")?,
            })
        })
        .transpose()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
            in_scope: vec!["example.test".into()],
            out_of_scope: vec![],
            authorized_windows: vec![[
                "2026-12-15T00:00:00Z".into(),
                "2026-12-22T00:00:00Z".into(),
            ]],
            prohibited_actions: vec![],
            permitted_actions: vec![],
        };
        let first = store.propose_roe_draft(&work.id, &draft).await.unwrap();
        draft.authorization_reference = "Changed reference".into();
        let second = store.propose_roe_draft(&work.id, &draft).await.unwrap();
        assert_eq!(second.version, first.version + 1);
        assert_ne!(second.sha256, first.sha256);
        assert_eq!(
            store.latest_roe_candidate(&work.id).await.unwrap(),
            Some(second)
        );
    }
}
