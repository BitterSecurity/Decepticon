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

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ClaimedWorkRun {
    pub intent: WorkRunIntent,
    pub generation: String,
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
    /// Close the exact intent when claiming fails or its post-claim check fails.
    pub async fn mark_failed_claim_attention(
        &self,
        work_id: &WorkId,
        intent_id: &str,
    ) -> Result<bool> {
        let changed = sqlx::query("UPDATE work_run_intents SET state = 'needs_attention' WHERE work_id = ? AND id = ? AND state IN ('pending', 'claimed')")
            .bind(work_id.as_str()).bind(intent_id).execute(&self.pool).await?.rows_affected();
        Ok(changed == 1)
    }
    pub(crate) async fn begin_claim_execution(&self, claim: &ClaimedWorkRun) -> Result<bool> {
        let changed = sqlx::query("INSERT INTO work_run_invocations (intent_id, generation, started_at) SELECT id, run_generation, ? FROM work_run_intents WHERE id = ? AND work_id = ? AND state = 'claimed' AND run_generation = ? AND run_generation IS NOT NULL ON CONFLICT(intent_id) DO NOTHING")
            .bind(Utc::now().to_rfc3339())
            .bind(&claim.intent.id)
            .bind(claim.intent.work_id.as_str())
            .bind(&claim.generation)
            .execute(&self.pool).await?.rows_affected();
        Ok(changed == 1)
    }

    /// The trusted host claims once; a retry must inspect state, never replay.
    pub async fn claim_run_intent(
        &self,
        work_id: &WorkId,
        intent_id: &str,
    ) -> Result<ClaimedWorkRun> {
        self.run_intent_at(work_id, intent_id, Utc::now()).await?;
        let generation = Uuid::new_v4().to_string();
        let claimed_at = Utc::now().to_rfc3339();
        let mut tx = self.pool.begin().await?;
        let changed = sqlx::query("UPDATE work_run_intents SET state = 'claimed', run_generation = ?, claimed_at = ? WHERE id = ? AND work_id = ? AND state = 'pending' AND run_generation IS NULL AND claimed_at IS NULL")
            .bind(&generation).bind(&claimed_at).bind(intent_id).bind(work_id.as_str())
            .execute(&mut *tx).await?.rows_affected();
        if changed != 1 {
            return Err(WorkStoreError::RequestConflict);
        }
        tx.commit().await?;
        self.claimed_run_at(work_id, intent_id, &generation, Utc::now())
            .await
    }

    /// Current protected claim prerequisite; the live OpenShell proof is separate.
    pub async fn claimed_run_at(
        &self,
        work_id: &WorkId,
        intent_id: &str,
        generation: &str,
        now: DateTime<Utc>,
    ) -> Result<ClaimedWorkRun> {
        let row = sqlx::query("SELECT * FROM work_run_intents WHERE id = ? AND work_id = ?")
            .bind(intent_id)
            .bind(work_id.as_str())
            .fetch_optional(&self.pool)
            .await?
            .ok_or(WorkStoreError::NeedsAttention)?;
        let recorded_generation: Option<String> = row.try_get("run_generation")?;
        let claimed_at: Option<String> = row.try_get("claimed_at")?;
        let intent = decode(row)?;
        if intent.state != WorkRunIntentState::Claimed
            || recorded_generation.as_deref() != Some(generation)
            || generation.is_empty()
            || claimed_at.as_deref().is_none_or(str::is_empty)
        {
            return Err(WorkStoreError::NeedsAttention);
        }
        if !intent.matches(&self.admission_window_at(work_id, now).await?.snapshot) {
            return Err(WorkStoreError::NeedsAttention);
        }
        let final_row = sqlx::query("SELECT * FROM work_run_intents WHERE id = ? AND work_id = ?")
            .bind(intent_id)
            .bind(work_id.as_str())
            .fetch_optional(&self.pool)
            .await?
            .ok_or(WorkStoreError::NeedsAttention)?;
        let final_generation: Option<String> = final_row.try_get("run_generation")?;
        let final_claimed_at: Option<String> = final_row.try_get("claimed_at")?;
        let final_intent = decode(final_row)?;
        if final_intent != intent
            || final_generation != recorded_generation
            || final_claimed_at != claimed_at
        {
            return Err(WorkStoreError::NeedsAttention);
        }
        Ok(ClaimedWorkRun {
            intent,
            generation: generation.to_owned(),
        })
    }

    /// Call once after acquiring the sole work-service lease on restart.
    pub async fn mark_interrupted_claims(&self) -> Result<u64> {
        let changed = sqlx::query(
            "UPDATE work_run_intents SET state = 'needs_attention' WHERE state = 'claimed'",
        )
        .execute(&self.pool)
        .await?
        .rows_affected();
        Ok(changed)
    }

    /// A setup failure closes only this claimed generation. A stale worker
    /// cannot change a newer or already ended run.
    pub async fn mark_claim_attention(
        &self,
        work_id: &WorkId,
        intent_id: &str,
        generation: &str,
    ) -> Result<bool> {
        if generation.is_empty() {
            return Err(WorkStoreError::InvalidInput("run generation is missing"));
        }
        let changed = sqlx::query("UPDATE work_run_intents SET state = 'needs_attention' WHERE work_id = ? AND id = ? AND state = 'claimed' AND run_generation = ?")
            .bind(work_id.as_str())
            .bind(intent_id)
            .bind(generation)
            .execute(&self.pool)
            .await?
            .rows_affected();
        Ok(changed == 1)
    }

    /// Records a separate operator action after approval. This creates no runtime capability.
    pub async fn request_run_intent(
        &self,
        work_id: &WorkId,
        request_id: &str,
        displayed_candidate_id: &str,
        displayed_sha: &str,
    ) -> Result<WorkRunIntent> {
        self.request_run_intent_with_selection(
            work_id,
            request_id,
            displayed_candidate_id,
            displayed_sha,
            None,
        )
        .await
    }

    pub async fn request_run_intent_with_selection(
        &self,
        work_id: &WorkId,
        request_id: &str,
        displayed_candidate_id: &str,
        displayed_sha: &str,
        displayed_selection_revision: Option<i64>,
    ) -> Result<WorkRunIntent> {
        validate_request_id(request_id)?;
        let window = self.admission_window_at(work_id, Utc::now()).await?;
        let snapshot = &window.snapshot;
        if snapshot.candidate_id != displayed_candidate_id || snapshot.roe_sha256 != displayed_sha {
            return Err(WorkStoreError::RequestConflict);
        }
        let mut tx = self.pool.begin().await?;
        let selection_row = sqlx::query(
            "SELECT revision, browser_enabled FROM work_instrument_selection WHERE work_id = ?",
        )
        .bind(work_id.as_str())
        .fetch_optional(&mut *tx)
        .await?;
        let selection_revision = selection_row
            .as_ref()
            .map(|row| row.get::<i64, _>("revision"))
            .unwrap_or(0);
        let browser_enabled = selection_row
            .as_ref()
            .map(|row| row.get::<i64, _>("browser_enabled"))
            .unwrap_or(0);
        let pinned_revision = displayed_selection_revision.unwrap_or(0);
        let pinned_browser = if displayed_selection_revision.is_some() {
            browser_enabled
        } else {
            0
        };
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
            let saved = sqlx::query("SELECT selection_revision FROM work_run_instruments WHERE intent_id = ? AND work_id = ?")
                .bind(&intent.id).bind(work_id.as_str()).fetch_optional(&mut *tx).await?;
            if displayed_selection_revision.is_some()
                && saved
                    .as_ref()
                    .is_none_or(|row| row.get::<i64, _>("selection_revision") != pinned_revision)
            {
                return Err(WorkStoreError::RequestConflict);
            }
            intent
        } else {
            if displayed_selection_revision.is_some_and(|value| value != selection_revision) {
                return Err(WorkStoreError::RequestConflict);
            }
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
            sqlx::query("INSERT INTO work_run_instruments (intent_id, work_id, selection_revision, browser_enabled) VALUES (?, ?, ?, ?)")
                .bind(&intent.id).bind(work_id.as_str()).bind(pinned_revision).bind(pinned_browser)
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

    async fn remove_later_schema(store: &WorkStore) {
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
    }

    #[tokio::test]
    async fn execution_start_is_single_use_across_store_reopen() {
        let home = tempfile::tempdir().unwrap();
        let store = WorkStore::open(home.path()).await.unwrap();
        let work = store
            .create_from_first_message("start-work", "Assess example.test")
            .await
            .unwrap();
        let candidate_id = Uuid::new_v4().to_string();
        let intent_id = Uuid::new_v4().to_string();
        let generation = Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO roe_candidates (id, work_id, version, document, sha256, policy_sha256, created_at, context_turn_sequence) VALUES (?, ?, 1, ?, 'roe', 'policy', '2026-12-16T00:00:00Z', 1)")
            .bind(&candidate_id).bind(work.id.as_str()).bind(b"fixture".as_slice()).execute(&store.pool).await.unwrap();
        sqlx::query("INSERT INTO work_run_intents (id, work_id, client_request_id, candidate_id, roe_sha256, policy_sha256, context_turn_sequence, created_at, state, run_generation, claimed_at) VALUES (?, ?, 'start-intent', ?, 'roe', 'policy', 1, '2026-12-16T00:00:00Z', 'claimed', ?, '2026-12-16T00:00:00Z')")
            .bind(&intent_id).bind(work.id.as_str()).bind(&candidate_id).bind(&generation).execute(&store.pool).await.unwrap();
        let intent = decode(
            sqlx::query("SELECT * FROM work_run_intents WHERE id = ?")
                .bind(&intent_id)
                .fetch_one(&store.pool)
                .await
                .unwrap(),
        )
        .unwrap();
        let claim = ClaimedWorkRun { intent, generation };
        assert!(store.begin_claim_execution(&claim).await.unwrap());
        assert!(!store.clone().begin_claim_execution(&claim).await.unwrap());
        drop(store);
        let reopened = WorkStore::open(home.path()).await.unwrap();
        assert!(!reopened.begin_claim_execution(&claim).await.unwrap());
    }

    #[tokio::test]
    async fn v9_index_gains_execution_ledger() {
        let home = tempfile::tempdir().unwrap();
        let store = WorkStore::open(home.path()).await.unwrap();
        remove_later_schema(&store).await;
        sqlx::query("DROP TABLE work_run_invocations")
            .execute(&store.pool)
            .await
            .unwrap();
        sqlx::query("PRAGMA user_version = 9")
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
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM work_run_invocations")
                .fetch_one(&reopened.pool)
                .await
                .unwrap(),
            0
        );
    }

    #[tokio::test]
    async fn v6_index_migrates_to_empty_intent_ledger() {
        let home = tempfile::tempdir().unwrap();
        let store = WorkStore::open(home.path()).await.unwrap();
        remove_later_schema(&store).await;
        sqlx::query("DROP TABLE work_run_invocations")
            .execute(&store.pool)
            .await
            .unwrap();
        sqlx::query("DROP TABLE work_run_events")
            .execute(&store.pool)
            .await
            .unwrap();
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
        assert_eq!(version, 15);
        assert_eq!(count, 0);
    }

    #[tokio::test]
    async fn v7_intents_gain_claim_columns_without_losing_pending_rows() {
        let home = tempfile::tempdir().unwrap();
        let store = WorkStore::open(home.path()).await.unwrap();
        remove_later_schema(&store).await;
        sqlx::query("DROP TABLE work_run_invocations")
            .execute(&store.pool)
            .await
            .unwrap();
        let work = store
            .create_from_first_message("migration-work", "Assess example.test")
            .await
            .unwrap();
        sqlx::query("DROP TABLE work_run_events")
            .execute(&store.pool)
            .await
            .unwrap();
        sqlx::query("ALTER TABLE work_run_intents DROP COLUMN claimed_at")
            .execute(&store.pool)
            .await
            .unwrap();
        sqlx::query("ALTER TABLE work_run_intents DROP COLUMN run_generation")
            .execute(&store.pool)
            .await
            .unwrap();
        sqlx::query("PRAGMA user_version = 7")
            .execute(&store.pool)
            .await
            .unwrap();
        let candidate_id = Uuid::new_v4().to_string();
        let intent_id = Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO roe_candidates (id, work_id, version, document, sha256, policy_sha256, created_at, context_turn_sequence) VALUES (?, ?, 1, ?, 'roe-digest', 'policy-digest', ?, 1)")
            .bind(&candidate_id).bind(work.id.as_str()).bind(b"migration fixture".as_slice())
            .bind("2026-12-16T00:00:00Z").execute(&store.pool).await.unwrap();
        sqlx::query("INSERT INTO work_run_intents (id, work_id, client_request_id, candidate_id, roe_sha256, policy_sha256, context_turn_sequence, created_at, state) VALUES (?, ?, 'migration-intent', ?, 'roe-digest', 'policy-digest', 1, '2026-12-16T00:00:00Z', 'pending')")
            .bind(&intent_id).bind(work.id.as_str()).bind(&candidate_id)
            .execute(&store.pool).await.unwrap();
        drop(store);
        let reopened = WorkStore::open(home.path()).await.unwrap();
        let version: i64 = sqlx::query_scalar("PRAGMA user_version")
            .fetch_one(&reopened.pool)
            .await
            .unwrap();
        assert_eq!(version, 15);
        let restored = sqlx::query("SELECT id, work_id, state, run_generation, claimed_at FROM work_run_intents WHERE id = ?")
            .bind(&intent_id).fetch_one(&reopened.pool).await.unwrap();
        assert_eq!(restored.try_get::<String, _>("id").unwrap(), intent_id);
        assert_eq!(
            restored.try_get::<String, _>("work_id").unwrap(),
            work.id.as_str()
        );
        assert_eq!(restored.try_get::<String, _>("state").unwrap(), "pending");
        assert_eq!(
            restored
                .try_get::<Option<String>, _>("run_generation")
                .unwrap(),
            None
        );
        assert_eq!(
            restored.try_get::<Option<String>, _>("claimed_at").unwrap(),
            None
        );
        let columns = sqlx::query("PRAGMA table_info(work_run_intents)")
            .fetch_all(&reopened.pool)
            .await
            .unwrap();
        assert!(
            columns
                .iter()
                .any(|row| row.try_get::<String, _>("name").unwrap() == "run_generation")
        );
        assert!(
            columns
                .iter()
                .any(|row| row.try_get::<String, _>("name").unwrap() == "claimed_at")
        );
    }

    #[tokio::test]
    async fn attention_transition_is_bound_to_the_claimed_generation() {
        let home = tempfile::tempdir().unwrap();
        let store = WorkStore::open(home.path()).await.unwrap();
        let work = store
            .create_from_first_message("attention-work", "Assess example.test")
            .await
            .unwrap();
        let candidate_id = Uuid::new_v4().to_string();
        let intent_id = Uuid::new_v4().to_string();
        let generation = Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO roe_candidates (id, work_id, version, document, sha256, policy_sha256, created_at, context_turn_sequence) VALUES (?, ?, 1, ?, 'roe', 'policy', '2026-12-16T00:00:00Z', 1)")
            .bind(&candidate_id).bind(work.id.as_str()).bind(b"fixture".as_slice())
            .execute(&store.pool).await.unwrap();
        sqlx::query("INSERT INTO work_run_intents (id, work_id, client_request_id, candidate_id, roe_sha256, policy_sha256, context_turn_sequence, created_at, state, run_generation, claimed_at) VALUES (?, ?, 'attention-intent', ?, 'roe', 'policy', 1, '2026-12-16T00:00:00Z', 'claimed', ?, '2026-12-16T00:00:00Z')")
            .bind(&intent_id).bind(work.id.as_str()).bind(&candidate_id).bind(&generation)
            .execute(&store.pool).await.unwrap();
        assert!(
            !store
                .mark_claim_attention(&work.id, &intent_id, "stale")
                .await
                .unwrap()
        );
        assert!(
            store
                .mark_claim_attention(&work.id, &intent_id, &generation)
                .await
                .unwrap()
        );
        assert!(
            !store
                .mark_claim_attention(&work.id, &intent_id, &generation)
                .await
                .unwrap()
        );
        let state: String = sqlx::query_scalar("SELECT state FROM work_run_intents WHERE id = ?")
            .bind(&intent_id)
            .fetch_one(&store.pool)
            .await
            .unwrap();
        assert_eq!(state, "needs_attention");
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
        let selected = store
            .set_instrument_selection(&work.id, &Uuid::new_v4().to_string(), 0, true)
            .await
            .unwrap();
        assert!(matches!(
            store
                .request_run_intent_with_selection(
                    &work.id,
                    "run-1",
                    &candidate.id,
                    &candidate.sha256,
                    Some(0)
                )
                .await,
            Err(WorkStoreError::RequestConflict)
        ));
        let first = store
            .request_run_intent_with_selection(
                &work.id,
                "run-1",
                &candidate.id,
                &candidate.sha256,
                Some(selected.revision),
            )
            .await
            .unwrap();
        assert_eq!(first.state, WorkRunIntentState::Pending);
        store
            .set_instrument_selection(
                &work.id,
                &Uuid::new_v4().to_string(),
                selected.revision,
                false,
            )
            .await
            .unwrap();
        assert!(
            store
                .run_instrument_selection(&work.id, &first.id)
                .await
                .unwrap()
                .browser_enabled
        );
        assert_eq!(
            store
                .request_run_intent_with_selection(
                    &work.id,
                    "run-1",
                    &candidate.id,
                    &candidate.sha256,
                    Some(selected.revision)
                )
                .await
                .unwrap(),
            first
        );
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
        let (one, two) = tokio::join!(
            reopened.claim_run_intent(&work.id, &first.id),
            reopened.claim_run_intent(&work.id, &first.id),
        );
        assert_eq!(usize::from(one.is_ok()) + usize::from(two.is_ok()), 1);
        let claimed = one.or(two).unwrap();
        assert_eq!(claimed.intent.state, WorkRunIntentState::Claimed);
        assert_eq!(
            reopened
                .claimed_run_at(&work.id, &first.id, &claimed.generation, Utc::now())
                .await
                .unwrap(),
            claimed
        );
        assert!(
            reopened
                .claimed_run_at(&work.id, &first.id, &claimed.generation, expired)
                .await
                .is_err()
        );
        let now = Utc::now().to_rfc3339();
        sqlx::query("INSERT INTO intake_turns (id, work_id, client_request_id, user_content, assistant_content, state, created_at, updated_at) VALUES (?, ?, 'test-late', 'late', 'late', 'completed', ?, ?)")
            .bind(Uuid::new_v4().to_string()).bind(work.id.as_str())
            .bind(&now).bind(&now).execute(&reopened.pool).await.unwrap();
        assert!(
            reopened
                .claimed_run_at(&work.id, &first.id, &claimed.generation, Utc::now())
                .await
                .is_err()
        );
        sqlx::query(
            "DELETE FROM intake_turns WHERE work_id = ? AND client_request_id = 'test-late'",
        )
        .bind(work.id.as_str())
        .execute(&reopened.pool)
        .await
        .unwrap();
        assert!(
            reopened
                .claim_run_intent(&work.id, &first.id)
                .await
                .is_err()
        );
        assert_eq!(reopened.mark_interrupted_claims().await.unwrap(), 1);
        assert!(
            reopened
                .claimed_run_at(&work.id, &first.id, &claimed.generation, Utc::now())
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
