use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::Row;
use uuid::Uuid;

use super::{Result, WorkId, WorkStore, WorkStoreError};

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ExecutionIntent {
    pub id: String,
    pub work_id: String,
    pub owner_nonce: String,
    pub request_id: String,
    pub generation: i64,
    pub candidate_id: String,
    pub operator_action_id: String,
    pub roe_sha256: String,
    pub policy_sha256: String,
    pub state: String,
    pub created_at: String,
}

fn active_window(document: &[u8], now: DateTime<Utc>) -> Result<()> {
    let value: serde_json::Value =
        serde_json::from_slice(document).map_err(|_| WorkStoreError::NeedsAttention)?;
    let windows = value
        .pointer("/machine_enforcement/authorized_windows")
        .and_then(serde_json::Value::as_array)
        .filter(|windows| !windows.is_empty())
        .ok_or(WorkStoreError::NeedsAttention)?;
    let mut active = false;
    for pair in windows {
        let pair = pair
            .as_array()
            .filter(|pair| pair.len() == 2)
            .ok_or(WorkStoreError::NeedsAttention)?;
        let parse = |item: &serde_json::Value| -> Result<DateTime<Utc>> {
            let text = item.as_str().ok_or(WorkStoreError::NeedsAttention)?;
            DateTime::parse_from_rfc3339(text)
                .map(|time| time.with_timezone(&Utc))
                .map_err(|_| WorkStoreError::NeedsAttention)
        };
        let start = parse(&pair[0])?;
        let end = parse(&pair[1])?;
        if start >= end {
            return Err(WorkStoreError::NeedsAttention);
        }
        active |= start <= now && now < end;
    }
    if !active {
        return Err(WorkStoreError::NeedsAttention);
    }
    if let Some(blackouts) = value.pointer("/machine_enforcement/blackout_windows") {
        let blackouts = blackouts.as_array().ok_or(WorkStoreError::NeedsAttention)?;
        for pair in blackouts {
            let pair = pair
                .as_array()
                .filter(|pair| pair.len() == 2)
                .ok_or(WorkStoreError::NeedsAttention)?;
            let parse = |item: &serde_json::Value| -> Result<DateTime<Utc>> {
                DateTime::parse_from_rfc3339(item.as_str().ok_or(WorkStoreError::NeedsAttention)?)
                    .map(|time| time.with_timezone(&Utc))
                    .map_err(|_| WorkStoreError::NeedsAttention)
            };
            let start = parse(&pair[0])?;
            let end = parse(&pair[1])?;
            if start >= end || (start <= now && now < end) {
                return Err(WorkStoreError::NeedsAttention);
            }
        }
    }
    Ok(())
}

impl WorkStore {
    pub async fn claim_execution_intent_at(
        &self,
        work_id: &WorkId,
        request_id: &str,
        expected_candidate_id: &str,
        expected_roe_sha256: &str,
        expected_operator_action_id: &str,
        now: DateTime<Utc>,
    ) -> Result<ExecutionIntent> {
        if request_id.trim().is_empty()
            || request_id.len() > 128
            || request_id.chars().any(char::is_control)
            || expected_candidate_id.is_empty()
            || expected_candidate_id.len() > 128
            || expected_operator_action_id.is_empty()
            || expected_operator_action_id.len() > 128
            || expected_roe_sha256.len() != 64
            || !expected_roe_sha256
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(WorkStoreError::InvalidInput(
                "invalid execution intent request",
            ));
        }
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let row = sqlx::query("SELECT w.state AS work_state, w.owner_nonce, a.candidate_id, a.operator_action_id, \
            a.document, a.sha256, a.policy_sha256, a.context_turn_sequence, a.publication_state, \
            c.document AS candidate_document, c.sha256 AS candidate_sha256, \
            c.policy_sha256 AS candidate_policy_sha256, c.context_turn_sequence AS candidate_turn_sequence \
            FROM works w JOIN roe_approvals a ON a.work_id = w.id \
            JOIN roe_candidates c ON c.id = a.candidate_id AND c.work_id = w.id WHERE w.id = ?")
            .bind(work_id.as_str()).fetch_optional(&mut *tx).await?
            .ok_or(WorkStoreError::NeedsAttention)?;
        let state: String = row.try_get("work_state")?;
        let publication: String = row.try_get("publication_state")?;
        let candidate_id: String = row.try_get("candidate_id")?;
        let sha: String = row.try_get("sha256")?;
        let policy_sha: String = row.try_get("policy_sha256")?;
        let document: Vec<u8> = row.try_get("document")?;
        if state != "approved"
            || publication != "approved"
            || candidate_id != expected_candidate_id
            || sha != expected_roe_sha256
            || row.try_get::<String, _>("operator_action_id")? != expected_operator_action_id
            || row.try_get::<Vec<u8>, _>("candidate_document")? != document
            || row.try_get::<String, _>("candidate_sha256")? != sha
            || row.try_get::<String, _>("candidate_policy_sha256")? != policy_sha
            || row.try_get::<i64, _>("candidate_turn_sequence")?
                != row.try_get::<i64, _>("context_turn_sequence")?
            || format!("{:x}", Sha256::digest(&document)) != sha
        {
            return Err(WorkStoreError::RequestConflict);
        }
        let sequence: i64 = row.try_get("context_turn_sequence")?;
        let latest: Option<(i64, String)> = sqlx::query_as(
            "SELECT sequence, state FROM intake_turns \
            WHERE work_id = ? ORDER BY sequence DESC LIMIT 1",
        )
        .bind(work_id.as_str())
        .fetch_optional(&mut *tx)
        .await?;
        if !matches!(latest, Some((last, state)) if last == sequence && state == "completed") {
            return Err(WorkStoreError::RequestConflict);
        }
        let unresolved: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM intake_turns WHERE work_id = ? AND state != 'completed'",
        )
        .bind(work_id.as_str())
        .fetch_one(&mut *tx)
        .await?;
        if unresolved != 0 {
            return Err(WorkStoreError::RequestConflict);
        }
        let prior = sqlx::query(
            "SELECT id, work_id, owner_nonce, request_id, generation, candidate_id, \
            operator_action_id, roe_sha256, policy_sha256, state, created_at \
            FROM execution_intents WHERE work_id = ? ORDER BY generation DESC LIMIT 1",
        )
        .bind(work_id.as_str())
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(prior) = prior {
            let intent = ExecutionIntent {
                id: prior.try_get("id")?,
                work_id: prior.try_get("work_id")?,
                owner_nonce: prior.try_get("owner_nonce")?,
                request_id: prior.try_get("request_id")?,
                generation: prior.try_get("generation")?,
                candidate_id: prior.try_get("candidate_id")?,
                operator_action_id: prior.try_get("operator_action_id")?,
                roe_sha256: prior.try_get("roe_sha256")?,
                policy_sha256: prior.try_get("policy_sha256")?,
                state: prior.try_get("state")?,
                created_at: prior.try_get("created_at")?,
            };
            if intent.request_id == request_id
                && intent.candidate_id == candidate_id
                && intent.roe_sha256 == sha
                && intent.policy_sha256 == policy_sha
                && intent.operator_action_id == row.try_get::<String, _>("operator_action_id")?
                && intent.owner_nonce == row.try_get::<String, _>("owner_nonce")?
            {
                return Ok(intent);
            }
            return Err(WorkStoreError::RequestConflict);
        }
        active_window(&document, now)?;
        let intent = ExecutionIntent {
            id: format!("intent-{}", Uuid::new_v4()),
            work_id: work_id.as_str().into(),
            owner_nonce: row.try_get("owner_nonce")?,
            request_id: request_id.into(),
            generation: 1,
            candidate_id,
            operator_action_id: row.try_get("operator_action_id")?,
            roe_sha256: sha,
            policy_sha256: policy_sha,
            state: "pending".into(),
            created_at: now.to_rfc3339(),
        };
        sqlx::query(
            "INSERT INTO execution_intents (id, work_id, owner_nonce, request_id, generation, \
            candidate_id, operator_action_id, roe_sha256, policy_sha256, state, created_at) \
            VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&intent.id)
        .bind(&intent.work_id)
        .bind(&intent.owner_nonce)
        .bind(&intent.request_id)
        .bind(intent.generation)
        .bind(&intent.candidate_id)
        .bind(&intent.operator_action_id)
        .bind(&intent.roe_sha256)
        .bind(&intent.policy_sha256)
        .bind(&intent.state)
        .bind(&intent.created_at)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(intent)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::work_store::ScopeDraft;

    fn time(value: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(value)
            .unwrap()
            .with_timezone(&Utc)
    }

    async fn ready() -> (tempfile::TempDir, WorkStore, WorkId, String, String, String) {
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
        let draft = ScopeDraft {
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
        };
        let candidate = store.propose_roe_draft(&work.id, &draft).await.unwrap();
        let approval = store
            .approve_roe(&work.id, &candidate.id, &candidate.sha256)
            .await
            .unwrap();
        (
            home,
            store,
            work.id,
            candidate.id,
            candidate.sha256,
            approval.operator_action_id,
        )
    }

    #[tokio::test]
    async fn claim_replays_across_restart_and_rejects_second_request() {
        let (home, store, id, candidate, sha, action) = ready().await;
        let now = time("2026-12-17T12:00:00Z");
        let first = store
            .claim_execution_intent_at(&id, "start-1", &candidate, &sha, &action, now)
            .await
            .unwrap();
        assert_eq!(first.state, "pending");
        assert_eq!(first.generation, 1);
        let reopened = WorkStore::open(home.path()).await.unwrap();
        let expired = time("2026-12-22T00:00:00Z");
        assert_eq!(
            reopened
                .claim_execution_intent_at(&id, "start-1", &candidate, &sha, &action, expired)
                .await
                .unwrap(),
            first
        );
        assert!(matches!(
            reopened
                .claim_execution_intent_at(
                    &id,
                    "start-1",
                    "stale-candidate",
                    &sha,
                    &action,
                    expired
                )
                .await,
            Err(WorkStoreError::RequestConflict)
        ));
        assert!(matches!(
            reopened
                .claim_execution_intent_at(&id, "start-2", &candidate, &sha, &action, expired)
                .await,
            Err(WorkStoreError::RequestConflict)
        ));
    }

    #[tokio::test]
    async fn concurrent_claims_admit_only_one_request() {
        let (home, first, id, candidate, sha, action) = ready().await;
        let second = WorkStore::open(home.path()).await.unwrap();
        let now = time("2026-12-17T12:00:00Z");
        let (a, b) = tokio::join!(
            first.claim_execution_intent_at(&id, "start-a", &candidate, &sha, &action, now),
            second.claim_execution_intent_at(&id, "start-b", &candidate, &sha, &action, now),
        );
        assert_eq!(a.is_ok() as u8 + b.is_ok() as u8, 1);
        assert!(matches!(
            a.as_ref().err().or(b.as_ref().err()),
            Some(WorkStoreError::RequestConflict)
        ));
    }

    #[tokio::test]
    async fn claim_requires_displayed_approval_and_active_window() {
        let (_home, store, id, candidate, sha, action) = ready().await;
        let now = time("2026-12-17T12:00:00Z");
        assert!(matches!(
            store
                .claim_execution_intent_at(&id, "start", "stale-candidate", &sha, &action, now)
                .await,
            Err(WorkStoreError::RequestConflict)
        ));
        assert!(matches!(
            store
                .claim_execution_intent_at(&id, "start", &candidate, &"0".repeat(64), &action, now)
                .await,
            Err(WorkStoreError::RequestConflict)
        ));
        assert!(matches!(
            store
                .claim_execution_intent_at(&id, "start", &candidate, &sha, "stale-action", now)
                .await,
            Err(WorkStoreError::RequestConflict)
        ));
        assert!(matches!(
            store
                .claim_execution_intent_at(
                    &id,
                    "start",
                    &candidate,
                    &sha,
                    &action,
                    time("2026-12-22T00:00:00Z")
                )
                .await,
            Err(WorkStoreError::NeedsAttention)
        ));
        sqlx::query("UPDATE roe_approvals SET publication_state = 'pending' WHERE work_id = ?")
            .bind(id.as_str())
            .execute(&store.pool)
            .await
            .unwrap();
        assert!(matches!(
            store
                .claim_execution_intent_at(&id, "start", &candidate, &sha, &action, now)
                .await,
            Err(WorkStoreError::RequestConflict)
        ));
        sqlx::query("DELETE FROM roe_approvals WHERE work_id = ?")
            .bind(id.as_str())
            .execute(&store.pool)
            .await
            .unwrap();
        assert!(matches!(
            store
                .claim_execution_intent_at(&id, "start", &candidate, &sha, &action, now)
                .await,
            Err(WorkStoreError::NeedsAttention)
        ));
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM execution_intents")
            .fetch_one(&store.pool)
            .await
            .unwrap();
        assert_eq!(count, 0);
    }
}
