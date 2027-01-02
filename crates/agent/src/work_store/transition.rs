//! Host-owned state transition after verified filesystem publication.

use sqlx::Row;
use uuid::Uuid;

use super::provisioning::prepare_work_paths;
use super::{Result, Work, WorkId, WorkState, WorkStore, WorkStoreError, work_from_row};

impl WorkStore {
    /// Publish and verify both paths before intake. This grants no execution.
    pub async fn provision(&self, id: &WorkId) -> Result<Option<Work>> {
        let row =
            sqlx::query("SELECT id, title, state, created_at, owner_nonce FROM works WHERE id = ?")
                .bind(id.as_str())
                .fetch_optional(&self.pool)
                .await?;
        let Some(row) = row else { return Ok(None) };
        let work = work_from_row(&row)?;
        if work.state == WorkState::NeedsAttention {
            return Err(WorkStoreError::NeedsAttention);
        }
        let nonce: String = row.try_get("owner_nonce")?;
        Uuid::parse_str(&nonce)
            .map_err(|_| WorkStoreError::InvalidStoredState("invalid owner nonce".into()))?;
        let Some(paths) = self.paths(id).await? else {
            return Ok(None);
        };
        let create_missing = work.state == WorkState::Provisioning;
        let published = match prepare_work_paths(&self.home, &paths, id, &nonce, create_missing) {
            Ok(published) => published,
            Err(error) => return Err(self.record_path_error(id, &nonce, error).await),
        };
        if let Err(error) = published.recheck(&self.home, &paths, id, &nonce) {
            return Err(self.record_path_error(id, &nonce, error).await);
        }
        if work.state == WorkState::Provisioning {
            sqlx::query(
                "UPDATE works SET state = 'interviewing' WHERE id = ? AND state = 'provisioning' AND owner_nonce = ?",
            )
            .bind(id.as_str())
            .bind(&nonce)
            .execute(&self.pool)
            .await?;
        }
        let Some(result) = self.get(id).await? else {
            return Ok(None);
        };
        if result.state == WorkState::NeedsAttention {
            return Err(WorkStoreError::NeedsAttention);
        }
        Ok(Some(result))
    }

    async fn record_path_error(
        &self,
        id: &WorkId,
        nonce: &str,
        error: WorkStoreError,
    ) -> WorkStoreError {
        if matches!(error, WorkStoreError::UnsafePath(_))
            && let Err(database_error) = sqlx::query(
                "UPDATE works SET state = 'needs_attention' WHERE id = ? AND owner_nonce = ?",
            )
            .bind(id.as_str())
            .bind(nonce)
            .execute(&self.pool)
            .await
        {
            return database_error.into();
        }
        error
    }
}
