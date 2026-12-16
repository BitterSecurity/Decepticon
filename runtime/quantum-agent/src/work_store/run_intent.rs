//! Durable operator intent. Pending records cannot execute a tool or create a sandbox.

use chrono::{DateTime, Utc};
use sqlx::Row;
use uuid::Uuid;

use super::{
    Result, WorkAdmissionSnapshot, WorkId, WorkStore, WorkStoreError, validate_request_id,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WorkRunIntentState {
    Pending,
    Claimed,
    NeedsAttention,
    Ended,
}

impl WorkRunIntentState {
    fn parse(value: &str) -> Result<Self> {
        match value {
            "pending" => Ok(Self::Pending),
            "claimed" => Ok(Self::Claimed),
            "needs_attention" => Ok(Self::NeedsAttention),
            "ended" => Ok(Self::Ended),
            _ => Err(WorkStoreError::InvalidStoredState(
                "invalid run intent state".into(),
            )),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkRunIntent {
    pub id: String,
    pub work_id: WorkId,
    pub client_request_id: String,
    pub candidate_id: String,
    pub roe_sha256: String,
    pub policy_sha256: String,
    pub context_turn_sequence: i64,
    pub created_at: String,
    pub state: WorkRunIntentState,
}

impl WorkRunIntent {
    fn matches(&self, snapshot: &WorkAdmissionSnapshot) -> bool {
        self.work_id == snapshot.work_id
            && self.candidate_id == snapshot.candidate_id
            && self.roe_sha256 == snapshot.roe_sha256
            && self.policy_sha256 == snapshot.policy_sha256
            && self.context_turn_sequence == snapshot.context_turn_sequence
    }
}

fn decode(row: sqlx::sqlite::SqliteRow) -> Result<WorkRunIntent> {
    use std::str::FromStr;
    let work_id: String = row.try_get("work_id")?;
    Ok(WorkRunIntent {
        id: row.try_get("id")?,
        work_id: WorkId::from_str(&work_id)?,
        client_request_id: row.try_get("client_request_id")?,
        candidate_id: row.try_get("candidate_id")?,
        roe_sha256: row.try_get("roe_sha256")?,
        policy_sha256: row.try_get("policy_sha256")?,
        context_turn_sequence: row.try_get("context_turn_sequence")?,
        created_at: row.try_get("created_at")?,
        state: WorkRunIntentState::parse(&row.try_get::<String, _>("state")?)?,
    })
}

impl WorkStore {
    /// Records a separate operator action after approval. This creates no runtime capability.
    pub async fn request_run_intent(
        &self,
        work_id: &WorkId,
        request_id: &str,
        displayed_candidate_id: &str,
        displayed_sha: &str,
    ) -> Result<WorkRunIntent> {
        validate_request_id(request_id)?;
        let window = self.admission_window_at(work_id, Utc::now()).await?;
        let snapshot = &window.snapshot;
        if snapshot.candidate_id != displayed_candidate_id || snapshot.roe_sha256 != displayed_sha {
            return Err(WorkStoreError::RequestConflict);
        }
        let mut tx = self.pool.begin().await?;
        let existing = sqlx::query(
            "SELECT * FROM work_run_intents WHERE work_id = ? AND client_request_id = ?",
        )
        .bind(work_id.as_str())
        .bind(request_id)
        .fetch_optional(&mut *tx)
        .await?;
        let intent = if let Some(row) = existing {
            let intent = decode(row)?;
            if intent.state != WorkRunIntentState::Pending || !intent.matches(snapshot) {
                return Err(WorkStoreError::RequestConflict);
            }
            intent
        } else {
            let active: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM work_run_intents WHERE work_id = ? AND state IN ('pending', 'claimed', 'needs_attention')")
                .bind(work_id.as_str()).fetch_one(&mut *tx).await?;
            if active != 0 {
                return Err(WorkStoreError::RequestConflict);
            }
            let intent = WorkRunIntent {
                id: Uuid::new_v4().to_string(),
                work_id: work_id.clone(),
                client_request_id: request_id.to_owned(),
                candidate_id: snapshot.candidate_id.clone(),
                roe_sha256: snapshot.roe_sha256.clone(),
                policy_sha256: snapshot.policy_sha256.clone(),
                context_turn_sequence: snapshot.context_turn_sequence,
                created_at: Utc::now().to_rfc3339(),
                state: WorkRunIntentState::Pending,
            };
            sqlx::query("INSERT INTO work_run_intents (id, work_id, client_request_id, candidate_id, roe_sha256, policy_sha256, context_turn_sequence, created_at, state) VALUES (?, ?, ?, ?, ?, ?, ?, ?, 'pending')")
                .bind(&intent.id).bind(work_id.as_str()).bind(request_id)
                .bind(&intent.candidate_id).bind(&intent.roe_sha256).bind(&intent.policy_sha256)
                .bind(intent.context_turn_sequence).bind(&intent.created_at)
                .execute(&mut *tx).await?;
            intent
        };
        tx.commit().await?;
        if self
            .admission_window_at(work_id, Utc::now())
            .await?
            .snapshot
            != *snapshot
        {
            return Err(WorkStoreError::NeedsAttention);
        }
        Ok(intent)
    }

    /// Non-granting prerequisite for a future runner; path checks may record a conflict.
    pub async fn run_intent_at(
        &self,
        work_id: &WorkId,
        intent_id: &str,
        now: DateTime<Utc>,
    ) -> Result<WorkRunIntent> {
        let row = sqlx::query("SELECT * FROM work_run_intents WHERE work_id = ? AND id = ?")
            .bind(work_id.as_str())
            .bind(intent_id)
            .fetch_optional(&self.pool)
            .await?
            .ok_or(WorkStoreError::NeedsAttention)?;
        let intent = decode(row)?;
        if intent.state != WorkRunIntentState::Pending
            || !intent.matches(&self.admission_window_at(work_id, now).await?.snapshot)
        {
            return Err(WorkStoreError::NeedsAttention);
        }
        let current = sqlx::query("SELECT * FROM work_run_intents WHERE work_id = ? AND id = ?")
            .bind(work_id.as_str())
            .bind(intent_id)
            .fetch_optional(&self.pool)
            .await?
            .ok_or(WorkStoreError::NeedsAttention)?;
        if decode(current)? != intent {
            return Err(WorkStoreError::NeedsAttention);
        }
        Ok(intent)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::work_store::ScopeDraft;

    #[tokio::test]
    async fn v6_index_migrates_to_empty_intent_ledger() {
        let home = tempfile::tempdir().unwrap();
        let store = WorkStore::open(home.path()).await.unwrap();
        sqlx::query("DROP TABLE work_run_intents")
            .execute(&store.pool)
            .await
            .unwrap();
        sqlx::query("PRAGMA user_version = 6")
            .execute(&store.pool)
            .await
            .unwrap();
        drop(store);
        let reopened = WorkStore::open(home.path()).await.unwrap();
        let version: i64 = sqlx::query_scalar("PRAGMA user_version")
            .fetch_one(&reopened.pool)
            .await
            .unwrap();
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM work_run_intents")
            .fetch_one(&reopened.pool)
            .await
            .unwrap();
        assert_eq!(version, 7);
        assert_eq!(count, 0);
    }

    #[tokio::test]
    async fn approved_intent_is_durable_idempotent_and_unique_per_work() {
        let home = tempfile::tempdir().unwrap();
        let store = WorkStore::open(home.path()).await.unwrap();
        let work = store
            .create_from_first_message("create", "Assess example.test")
            .await
            .unwrap();
        store.provision(&work.id).await.unwrap();
        let turn = store
            .claim_intake_turn(&work.id, "test-model")
            .await
            .unwrap()
            .unwrap();
        store
            .complete_intake_turn(&turn, "Scope reviewed.")
            .await
            .unwrap();
        let draft = ScopeDraft {
            client: "Synthetic client".into(),
            authorization_reference: "Synthetic authority".into(),
            start_date: "2026-12-15".into(),
            end_date: "2027-12-31".into(),
            testing_window: "UTC".into(),
            engagement_type: "external".into(),
            in_scope: vec!["example.test".into()],
            out_of_scope: vec![],
            authorized_windows: vec![[
                "2026-12-15T00:00:00Z".into(),
                "2027-12-31T00:00:00Z".into(),
            ]],
            prohibited_actions: vec![],
            permitted_actions: vec![],
        };
        let candidate = store.propose_roe_draft(&work.id, &draft).await.unwrap();
        assert!(
            store
                .request_run_intent(&work.id, "run-1", &candidate.id, &candidate.sha256)
                .await
                .is_err()
        );
        store
            .approve_roe(&work.id, &candidate.id, &candidate.sha256)
            .await
            .unwrap();
        assert!(matches!(
            store
                .request_run_intent(&work.id, "run-1", &candidate.id, "wrong")
                .await,
            Err(WorkStoreError::RequestConflict)
        ));
        let first = store
            .request_run_intent(&work.id, "run-1", &candidate.id, &candidate.sha256)
            .await
            .unwrap();
        assert_eq!(first.state, WorkRunIntentState::Pending);
        assert_eq!(
            store
                .request_run_intent(&work.id, "run-1", &candidate.id, &candidate.sha256)
                .await
                .unwrap(),
            first
        );
        assert!(matches!(
            store
                .request_run_intent(&work.id, "run-2", &candidate.id, &candidate.sha256)
                .await,
            Err(WorkStoreError::RequestConflict)
        ));
        drop(store);
        let reopened = WorkStore::open(home.path()).await.unwrap();
        assert_eq!(
            reopened
                .run_intent_at(&work.id, &first.id, Utc::now())
                .await
                .unwrap(),
            first
        );
        let expired = DateTime::parse_from_rfc3339("2028-01-01T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        assert!(
            reopened
                .run_intent_at(&work.id, &first.id, expired)
                .await
                .is_err()
        );
        sqlx::query("UPDATE work_run_intents SET state = 'needs_attention' WHERE id = ?")
            .bind(&first.id)
            .execute(&reopened.pool)
            .await
            .unwrap();
        assert!(matches!(
            reopened
                .request_run_intent(&work.id, "run-2", &candidate.id, &candidate.sha256)
                .await,
            Err(WorkStoreError::RequestConflict)
        ));
        let path = home
            .path()
            .join("workspace")
            .join(work.id.as_str())
            .join("plan/roe.json");
        std::fs::write(&path, b"altered").unwrap();
        assert!(
            reopened
                .run_intent_at(&work.id, &first.id, Utc::now())
                .await
                .is_err()
        );
        assert!(
            reopened
                .request_run_intent(&work.id, "run-1", &candidate.id, &candidate.sha256)
                .await
                .is_err()
        );
    }
}
