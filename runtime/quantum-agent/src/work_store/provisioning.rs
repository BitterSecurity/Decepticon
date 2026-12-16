#[cfg(not(any(target_os = "linux", windows)))]
use std::path::Path;

use serde::{Deserialize, Serialize};
use sqlx::Row;
use uuid::Uuid;

use super::{Result, Work, WorkId, WorkPaths, WorkState, WorkStore, WorkStoreError, work_from_row};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux::provision_filesystem;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows::provision_filesystem;

#[derive(Clone, Copy)]
enum PathKind {
    Workspace,
    TrustedState,
}

impl PathKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Workspace => "workspace",
            Self::TrustedState => "trusted_state",
        }
    }
}

#[derive(Serialize, Deserialize, Eq, PartialEq)]
struct OwnerMarker {
    version: u32,
    work_id: String,
    owner_nonce: String,
    kind: String,
}

impl OwnerMarker {
    fn new(id: &WorkId, nonce: &str, kind: PathKind) -> Self {
        Self {
            version: 1,
            work_id: id.as_str().to_owned(),
            owner_nonce: nonce.to_owned(),
            kind: kind.as_str().to_owned(),
        }
    }
}

impl WorkStore {
    pub(super) async fn verify_approved_roe(&self, id: &WorkId, bytes: &[u8]) -> Result<()> {
        let nonce: String = sqlx::query_scalar("SELECT owner_nonce FROM works WHERE id = ?")
            .bind(id.as_str())
            .fetch_optional(&self.pool)
            .await?
            .ok_or(WorkStoreError::NeedsAttention)?;
        let paths = self.paths_for(id);
        let workspace_marker = OwnerMarker::new(id, &nonce, PathKind::Workspace);
        let state_marker = OwnerMarker::new(id, &nonce, PathKind::TrustedState);
        let held =
            provision_filesystem(&self.home, &paths, &workspace_marker, &state_marker, false)?;
        held.recheck(&self.home, &paths, &workspace_marker, &state_marker)?;
        held.verify_roe(&paths, bytes)?;
        held.recheck(&self.home, &paths, &workspace_marker, &state_marker)
    }

    pub(super) async fn publish_approved_roe(&self, id: &WorkId, bytes: &[u8]) -> Result<()> {
        let row = sqlx::query("SELECT owner_nonce FROM works WHERE id = ?")
            .bind(id.as_str())
            .fetch_optional(&self.pool)
            .await?
            .ok_or(WorkStoreError::NeedsAttention)?;
        let nonce: String = row.try_get("owner_nonce")?;
        let paths = self.paths_for(id);
        let workspace_marker = OwnerMarker::new(id, &nonce, PathKind::Workspace);
        let state_marker = OwnerMarker::new(id, &nonce, PathKind::TrustedState);
        let held =
            provision_filesystem(&self.home, &paths, &workspace_marker, &state_marker, false)?;
        held.recheck(&self.home, &paths, &workspace_marker, &state_marker)?;
        held.publish_roe(&paths, bytes)?;
        held.recheck(&self.home, &paths, &workspace_marker, &state_marker)
    }

    /// Publish and verify both work paths before an intake model call may run.
    /// This never writes RoE, admits a run or creates a sandbox.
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
        let paths = self.paths_for(id);
        let workspace_marker = OwnerMarker::new(id, &nonce, PathKind::Workspace);
        let state_marker = OwnerMarker::new(id, &nonce, PathKind::TrustedState);
        let create_missing = work.state == WorkState::Provisioning;
        let published = match provision_filesystem(
            &self.home,
            &paths,
            &workspace_marker,
            &state_marker,
            create_missing,
        ) {
            Ok(published) => published,
            Err(error) => return Err(self.record_path_error(id, &nonce, error).await),
        };
        if let Err(error) = published.recheck(&self.home, &paths, &workspace_marker, &state_marker)
        {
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

#[cfg(not(any(target_os = "linux", windows)))]
struct PublishedWorkPaths;

#[cfg(not(any(target_os = "linux", windows)))]
fn provision_filesystem(
    _home: &Path,
    _paths: &WorkPaths,
    _workspace_marker: &OwnerMarker,
    _state_marker: &OwnerMarker,
    _create_missing: bool,
) -> Result<PublishedWorkPaths> {
    Err(WorkStoreError::UnsupportedPublication)
}

#[cfg(not(any(target_os = "linux", windows)))]
impl PublishedWorkPaths {
    fn verify_roe(&self, _paths: &WorkPaths, _bytes: &[u8]) -> Result<()> {
        Err(WorkStoreError::UnsupportedPublication)
    }

    fn publish_roe(&self, _paths: &WorkPaths, _bytes: &[u8]) -> Result<()> {
        Err(WorkStoreError::UnsupportedPublication)
    }

    fn recheck(
        &self,
        _home: &Path,
        _paths: &WorkPaths,
        _workspace_marker: &OwnerMarker,
        _state_marker: &OwnerMarker,
    ) -> Result<()> {
        Err(WorkStoreError::UnsupportedPublication)
    }
}

#[cfg(all(test, target_os = "linux"))]
pub(super) fn publish_first_path_for_test(
    paths: &WorkPaths,
    id: &WorkId,
    nonce: &str,
) -> Result<()> {
    linux::publish_first_path_for_test(paths, &OwnerMarker::new(id, nonce, PathKind::Workspace))
}
