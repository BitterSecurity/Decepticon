use serde::Serialize;
use sqlx::Row;

use super::{Result, WorkId, WorkStore, WorkStoreError, validate_request_id};

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct InstrumentSelection {
    pub revision: i64,
    pub browser_enabled: bool,
}

impl WorkStore {
    pub async fn instrument_selection(&self, work_id: &WorkId) -> Result<InstrumentSelection> {
        self.get(work_id)
            .await?
            .ok_or(WorkStoreError::NeedsAttention)?;
        let row = sqlx::query(
            "SELECT revision, browser_enabled FROM work_instrument_selection WHERE work_id = ?",
        )
        .bind(work_id.as_str())
        .fetch_optional(&self.pool)
        .await?;
        row.map(|row| {
            Ok(InstrumentSelection {
                revision: row.try_get("revision")?,
                browser_enabled: row.try_get::<i64, _>("browser_enabled")? == 1,
            })
        })
        .transpose()
        .map(|value| {
            value.unwrap_or(InstrumentSelection {
                revision: 0,
                browser_enabled: false,
            })
        })
    }

    pub async fn set_instrument_selection(
        &self,
        work_id: &WorkId,
        request_id: &str,
        expected_revision: i64,
        browser_enabled: bool,
    ) -> Result<InstrumentSelection> {
        validate_request_id(request_id)?;
        if expected_revision < 0 {
            return Err(WorkStoreError::InvalidInput("invalid instrument revision"));
        }
        self.get(work_id)
            .await?
            .ok_or(WorkStoreError::NeedsAttention)?;
        let mut tx = self.pool.begin().await?;
        if let Some(row) = sqlx::query("SELECT expected_revision, browser_enabled, result_revision FROM work_instrument_requests WHERE work_id = ? AND request_id = ?")
            .bind(work_id.as_str()).bind(request_id).fetch_optional(&mut *tx).await? {
            if row.try_get::<i64, _>("expected_revision")? != expected_revision || row.try_get::<i64, _>("browser_enabled")? != i64::from(browser_enabled) { return Err(WorkStoreError::RequestConflict); }
            return Ok(InstrumentSelection { revision: row.try_get("result_revision")?, browser_enabled });
        }
        let row = sqlx::query(
            "SELECT revision, browser_enabled FROM work_instrument_selection WHERE work_id = ?",
        )
        .bind(work_id.as_str())
        .fetch_optional(&mut *tx)
        .await?;
        let current = row
            .as_ref()
            .map(|row| row.get::<i64, _>("revision"))
            .unwrap_or(0);
        if current != expected_revision {
            return Err(WorkStoreError::RequestConflict);
        }
        let next = current
            .checked_add(1)
            .ok_or(WorkStoreError::InvalidInput("instrument revision overflow"))?;
        sqlx::query("INSERT INTO work_instrument_selection (work_id, revision, browser_enabled) VALUES (?, ?, ?) ON CONFLICT(work_id) DO UPDATE SET revision = excluded.revision, browser_enabled = excluded.browser_enabled WHERE work_instrument_selection.revision = ?")
            .bind(work_id.as_str()).bind(next).bind(i64::from(browser_enabled)).bind(current).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO work_instrument_requests (work_id, request_id, expected_revision, browser_enabled, result_revision) VALUES (?, ?, ?, ?, ?)")
            .bind(work_id.as_str()).bind(request_id).bind(current).bind(i64::from(browser_enabled)).bind(next).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(InstrumentSelection {
            revision: next,
            browser_enabled,
        })
    }

    pub async fn run_instrument_selection(
        &self,
        work_id: &WorkId,
        intent_id: &str,
    ) -> Result<InstrumentSelection> {
        let row = sqlx::query("SELECT s.selection_revision, s.browser_enabled FROM work_run_instruments s JOIN work_run_intents i ON i.id = s.intent_id WHERE s.intent_id = ? AND s.work_id = ? AND i.work_id = ?")
            .bind(intent_id).bind(work_id.as_str()).bind(work_id.as_str()).fetch_optional(&self.pool).await?;
        row.map(|row| {
            Ok(InstrumentSelection {
                revision: row.try_get("selection_revision")?,
                browser_enabled: row.try_get::<i64, _>("browser_enabled")? == 1,
            })
        })
        .transpose()
        .map(|value| {
            value.unwrap_or(InstrumentSelection {
                revision: 0,
                browser_enabled: false,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[tokio::test]
    async fn work_selection_is_revisioned_idempotent_and_isolated() {
        let home = tempfile::tempdir().unwrap();
        let store = WorkStore::open(home.path()).await.unwrap();
        let a = store
            .create_from_first_message("instruments-a", "Assess A")
            .await
            .unwrap();
        let b = store
            .create_from_first_message("instruments-b", "Assess B")
            .await
            .unwrap();
        assert_eq!(store.instrument_selection(&a.id).await.unwrap().revision, 0);
        let request = Uuid::new_v4().to_string();
        let selected = store
            .set_instrument_selection(&a.id, &request, 0, true)
            .await
            .unwrap();
        assert_eq!(
            selected,
            InstrumentSelection {
                revision: 1,
                browser_enabled: true
            }
        );
        assert_eq!(
            store
                .set_instrument_selection(&a.id, &request, 0, true)
                .await
                .unwrap(),
            selected
        );
        assert!(matches!(
            store
                .set_instrument_selection(&a.id, &request, 0, false)
                .await,
            Err(WorkStoreError::RequestConflict)
        ));
        assert!(matches!(
            store
                .set_instrument_selection(&a.id, &Uuid::new_v4().to_string(), 0, false)
                .await,
            Err(WorkStoreError::RequestConflict)
        ));
        assert_eq!(
            store.instrument_selection(&b.id).await.unwrap(),
            InstrumentSelection {
                revision: 0,
                browser_enabled: false
            }
        );
    }
}
