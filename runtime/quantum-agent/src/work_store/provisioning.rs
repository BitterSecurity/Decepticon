use std::{fs, path::Path};

#[cfg(target_os = "linux")]
use std::{
    fs::{File, OpenOptions},
    io::{Read, Write},
};

use serde::{Deserialize, Serialize};
use sqlx::Row;
use uuid::Uuid;

use super::{
    Result, Work, WorkId, WorkState, WorkStore, WorkStoreError, ensure_directory, work_from_row,
};

#[cfg(target_os = "linux")]
const MARKER_NAME: &str = ".decepticon-work.json";
#[cfg(target_os = "linux")]
const MAX_MARKER_BYTES: u64 = 4096;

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
        let filesystem_result = (|| {
            publish_or_verify(&paths.workspace, &workspace_marker, create_missing)?;
            publish_or_verify(&paths.trusted_state, &state_marker, create_missing)?;
            Ok(())
        })();
        if let Err(error) = filesystem_result {
            if matches!(error, WorkStoreError::UnsafePath(_)) {
                sqlx::query(
                    "UPDATE works SET state = 'needs_attention' WHERE id = ? AND owner_nonce = ?",
                )
                .bind(id.as_str())
                .bind(&nonce)
                .execute(&self.pool)
                .await?;
            }
            return Err(error);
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
}

fn publish_or_verify(path: &Path, marker: &OwnerMarker, create_missing: bool) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| WorkStoreError::UnsafePath(path.to_path_buf()))?;
    ensure_directory(parent)?;
    match fs::symlink_metadata(path) {
        Ok(_) => return verify_path(path, marker),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    if !create_missing {
        return Err(WorkStoreError::UnsafePath(path.to_path_buf()));
    }
    #[cfg(not(target_os = "linux"))]
    return Err(WorkStoreError::UnsupportedPublication);

    #[cfg(target_os = "linux")]
    {
        let stage = parent.join(format!(".creating-{}-{}", marker.work_id, Uuid::new_v4()));
        create_private_directory(&stage)?;
        let marker_path = stage.join(MARKER_NAME);
        let mut file = create_private_file(&marker_path)?;
        file.write_all(&serde_json::to_vec(marker).map_err(|_| {
            WorkStoreError::InvalidStoredState("cannot serialize work marker".into())
        })?)?;
        file.sync_all()?;
        File::open(&stage)?.sync_all()?;
        match publish_no_replace(&stage, path, parent) {
            Ok(()) => verify_path(path, marker),
            Err(WorkStoreError::Io(error)) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                verify_path(path, marker)?;
                if fs::remove_file(&marker_path).is_ok() {
                    let _ = fs::remove_dir(&stage);
                }
                Ok(())
            }
            Err(error) => Err(error),
        }
    }
}

#[cfg(target_os = "linux")]
fn verify_path(path: &Path, expected: &OwnerMarker) -> Result<()> {
    use rustix::fs::{Mode, OFlags, openat};
    use std::os::unix::fs::MetadataExt;
    let owner = rustix::process::geteuid().as_raw();
    let parent = path
        .parent()
        .ok_or_else(|| WorkStoreError::UnsafePath(path.to_path_buf()))?;
    let parent_dir = File::open(parent)?;
    let parent_metadata = parent_dir.metadata()?;
    if !parent_metadata.is_dir()
        || parent_metadata.uid() != owner
        || parent_metadata.mode() & 0o022 != 0
    {
        return Err(WorkStoreError::UnsafePath(parent.to_path_buf()));
    }
    let name = path
        .file_name()
        .ok_or_else(|| WorkStoreError::UnsafePath(path.to_path_buf()))?;
    let directory_fd = openat(
        &parent_dir,
        name,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW,
        Mode::empty(),
    )
    .map_err(|_| WorkStoreError::UnsafePath(path.to_path_buf()))?;
    let directory = File::from(directory_fd);
    let directory_metadata = directory.metadata()?;
    if directory_metadata.uid() != owner || directory_metadata.mode() & 0o7777 != 0o700 {
        return Err(WorkStoreError::UnsafePath(path.to_path_buf()));
    }
    let marker_fd = openat(
        &directory,
        MARKER_NAME,
        OFlags::RDONLY | OFlags::NOFOLLOW,
        Mode::empty(),
    )
    .map_err(|_| WorkStoreError::UnsafePath(path.join(MARKER_NAME)))?;
    let marker_file = File::from(marker_fd);
    let metadata = marker_file.metadata()?;
    if !metadata.is_file()
        || metadata.uid() != owner
        || metadata.mode() & 0o7777 != 0o600
        || metadata.len() > MAX_MARKER_BYTES
    {
        return Err(WorkStoreError::UnsafePath(path.join(MARKER_NAME)));
    }
    let mut content = Vec::with_capacity(metadata.len() as usize);
    marker_file
        .take(MAX_MARKER_BYTES + 1)
        .read_to_end(&mut content)?;
    if content.len() as u64 > MAX_MARKER_BYTES
        || serde_json::from_slice::<OwnerMarker>(&content)
            .ok()
            .as_ref()
            != Some(expected)
    {
        return Err(WorkStoreError::UnsafePath(path.to_path_buf()));
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn verify_path(path: &Path, _expected: &OwnerMarker) -> Result<()> {
    Err(WorkStoreError::UnsafePath(path.to_path_buf()))
}

#[cfg(target_os = "linux")]
fn publish_no_replace(stage: &Path, final_path: &Path, parent: &Path) -> Result<()> {
    use rustix::fs::{RenameFlags, renameat_with};
    let directory = File::open(parent)?;
    renameat_with(
        &directory,
        stage
            .file_name()
            .ok_or_else(|| WorkStoreError::UnsafePath(stage.to_path_buf()))?,
        &directory,
        final_path
            .file_name()
            .ok_or_else(|| WorkStoreError::UnsafePath(final_path.to_path_buf()))?,
        RenameFlags::NOREPLACE,
    )
    .map_err(|error| {
        if error == rustix::io::Errno::NOSYS || error == rustix::io::Errno::INVAL {
            WorkStoreError::UnsupportedPublication
        } else {
            WorkStoreError::Io(std::io::Error::from_raw_os_error(error.raw_os_error()))
        }
    })?;
    directory.sync_all()?;
    Ok(())
}

#[cfg(target_os = "linux")]
fn create_private_directory(path: &Path) -> Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new().mode(0o700).create(path)?;
    Ok(())
}

#[cfg(target_os = "linux")]
fn create_private_file(path: &Path) -> Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    Ok(OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?)
}

#[cfg(all(test, target_os = "linux"))]
pub(super) fn publish_first_path_for_test(
    paths: &super::WorkPaths,
    id: &WorkId,
    nonce: &str,
) -> Result<()> {
    publish_or_verify(
        &paths.workspace,
        &OwnerMarker::new(id, nonce, PathKind::Workspace),
        true,
    )
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn atomic_publication_does_not_replace_an_existing_empty_directory() {
        let root = tempfile::tempdir().unwrap();
        let stage = root.path().join("stage");
        let final_path = root.path().join("final");
        fs::create_dir(&stage).unwrap();
        fs::create_dir(&final_path).unwrap();
        let result = publish_no_replace(&stage, &final_path, root.path());
        assert!(
            matches!(result, Err(WorkStoreError::Io(ref error)) if error.kind() == std::io::ErrorKind::AlreadyExists)
        );
        assert!(stage.is_dir());
        assert!(final_path.is_dir());
        assert!(fs::read_dir(&final_path).unwrap().next().is_none());
    }
}
