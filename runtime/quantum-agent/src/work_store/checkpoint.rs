use std::{path::Path, time::Duration};

use chrono::Utc;
use quantum_agent_checkpoint_sqlite::SqliteSaver;
use quantum_agent_harness::prelude::Saver;
use rusqlite::{Connection, OpenFlags};

use super::{ClaimedWorkRun, Result, WorkStore, WorkStoreError};

pub struct WorkCheckpoint {
    pub(super) saver: Saver,
    pub(super) thread_id: String,
    pub(super) claim: ClaimedWorkRun,
    pub(super) _store: WorkStore,
}

impl WorkCheckpoint {
    pub(crate) fn saver(&self) -> &Saver {
        &self.saver
    }

    pub(crate) fn thread_id(&self) -> &str {
        &self.thread_id
    }
}

impl WorkStore {
    pub async fn open_checkpoint(&self, claim: &ClaimedWorkRun) -> Result<WorkCheckpoint> {
        let work_id = &claim.intent.work_id;
        let current = self
            .claimed_run_at(work_id, &claim.intent.id, &claim.generation, Utc::now())
            .await?;
        if current != *claim {
            return Err(WorkStoreError::NeedsAttention);
        }

        let database = self.home.join("state/engagements/index.sqlite");
        let saver = tokio::task::spawn_blocking(move || open_saver(&database))
            .await
            .map_err(|error| WorkStoreError::Checkpoint(error.to_string()))??;

        let current = self
            .claimed_run_at(work_id, &claim.intent.id, &claim.generation, Utc::now())
            .await?;
        if current != *claim {
            return Err(WorkStoreError::NeedsAttention);
        }
        Ok(WorkCheckpoint {
            saver,
            thread_id: format!(
                "work:{}:intent:{}:generation:{}",
                work_id.as_str(),
                claim.intent.id,
                claim.generation
            ),
            claim: claim.clone(),
            _store: self.clone(),
        })
    }
}

fn open_saver(path: &Path) -> Result<Saver> {
    let connection = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)
        .map_err(|error| WorkStoreError::Checkpoint(error.to_string()))?;
    connection
        .busy_timeout(Duration::from_secs(5))
        .map_err(|error| WorkStoreError::Checkpoint(error.to_string()))?;
    connection
        .execute_batch("PRAGMA synchronous=FULL;")
        .map_err(|error| WorkStoreError::Checkpoint(error.to_string()))?;
    let sqlite = SqliteSaver::from_conn(connection)
        .map_err(|error| WorkStoreError::Checkpoint(error.to_string()))?;
    Ok(Saver::new(sqlite))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use quantum_agent_harness::prelude::{
        AgentOpts, GenericFakeChatModel, Input, RunOpts, create_quantum_agent, get_state, invoke_v2,
    };
    use serde_json::json;

    use super::*;
    use crate::work_store::{WorkRunIntent, WorkRunIntentState};

    #[tokio::test]
    async fn sqlite_checkpoint_survives_work_store_reopen() {
        let home = tempfile::tempdir().unwrap();
        let store = WorkStore::open(home.path()).await.unwrap();
        let path = home.path().join("state/engagements/index.sqlite");
        let graph = Arc::new(
            create_quantum_agent(
                Arc::new(GenericFakeChatModel::new([json!("ready")])),
                AgentOpts::default(),
            )
            .unwrap(),
        );
        let saver = open_saver(&path).unwrap();
        invoke_v2(
            &graph,
            &saver,
            "work:one:intent:one:generation:one",
            Input::Value(json!({"messages": [{"role": "user", "content": "hello"}]})),
            &RunOpts::default(),
        )
        .await
        .unwrap();
        drop(saver);
        drop(store);

        let _reopened = WorkStore::open(home.path()).await.unwrap();
        let saver = open_saver(&path).unwrap();
        let saved = get_state(
            &graph,
            &saver,
            "work:one:intent:one:generation:one",
            None,
            false,
        )
        .await
        .unwrap();
        assert!(saved.checkpoint_id.is_some());
        let other = get_state(
            &graph,
            &saver,
            "work:two:intent:two:generation:two",
            None,
            false,
        )
        .await
        .unwrap();
        assert!(other.checkpoint_id.is_none());
    }

    #[tokio::test]
    async fn wrong_generation_cannot_open_checkpoint() {
        let home = tempfile::tempdir().unwrap();
        let store = WorkStore::open(home.path()).await.unwrap();
        let work = store
            .create_from_first_message("checkpoint-request", "Assess example.test")
            .await
            .unwrap();
        let candidate_id = uuid::Uuid::new_v4().to_string();
        let intent_id = uuid::Uuid::new_v4().to_string();
        let actual_generation = uuid::Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO roe_candidates (id, work_id, version, document, sha256, policy_sha256, created_at, context_turn_sequence) VALUES (?, ?, 1, ?, 'roe', 'policy', '2026-12-16T00:00:00Z', 1)")
            .bind(&candidate_id).bind(work.id.as_str()).bind(b"fixture".as_slice())
            .execute(&store.pool).await.unwrap();
        sqlx::query("INSERT INTO work_run_intents (id, work_id, client_request_id, candidate_id, roe_sha256, policy_sha256, context_turn_sequence, created_at, state, run_generation, claimed_at) VALUES (?, ?, 'checkpoint-request', ?, 'roe', 'policy', 1, '2026-12-16T00:00:00Z', 'claimed', ?, '2026-12-16T00:00:00Z')")
            .bind(&intent_id).bind(work.id.as_str()).bind(&candidate_id).bind(&actual_generation)
            .execute(&store.pool).await.unwrap();
        let claim = ClaimedWorkRun {
            intent: WorkRunIntent {
                id: intent_id,
                work_id: work.id,
                client_request_id: "checkpoint-request".into(),
                candidate_id,
                roe_sha256: "roe".into(),
                policy_sha256: "policy".into(),
                context_turn_sequence: 1,
                created_at: "2026-12-16T00:00:00Z".into(),
                state: WorkRunIntentState::Claimed,
            },
            generation: uuid::Uuid::new_v4().to_string(),
        };
        assert!(matches!(
            store.open_checkpoint(&claim).await,
            Err(WorkStoreError::NeedsAttention)
        ));
    }
}
