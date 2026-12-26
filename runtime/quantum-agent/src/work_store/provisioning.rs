//! Host publication of owner-marked work directories.
//! A prepared path is not a work-state transition or an execution grant.

use std::path::Path;

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
use serde::{Deserialize, Serialize};

use super::{Result, WorkId, WorkPaths, WorkStoreError};

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod linux;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use linux::{PublishedWorkPaths, provision_filesystem};
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows::{PublishedWorkPaths, provision_filesystem};

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
#[derive(Clone, Copy)]
enum PathKind {
    Workspace,
    TrustedState,
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
impl PathKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Workspace => "workspace",
            Self::TrustedState => "trusted_state",
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
#[derive(Serialize, Deserialize, Eq, PartialEq)]
struct OwnerMarker {
    version: u32,
    work_id: String,
    owner_nonce: String,
    kind: String,
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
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

/// Holds directory handles until the host verifies that their pathnames still
/// refer to the same directories. This does not mark a work as Interviewing.
pub struct PreparedWorkPaths {
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    inner: PublishedWorkPaths,
}

impl PreparedWorkPaths {
    pub(super) fn verify_roe(&self, paths: &WorkPaths, bytes: &[u8]) -> Result<()> {
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        {
            self.inner.verify_roe(paths, bytes)
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
        {
            let _ = (paths, bytes);
            Err(WorkStoreError::UnsupportedPublication)
        }
    }

    pub(super) fn publish_roe(&self, paths: &WorkPaths, bytes: &[u8]) -> Result<()> {
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        {
            self.inner.publish_roe(paths, bytes)
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
        {
            let _ = (paths, bytes);
            Err(WorkStoreError::UnsupportedPublication)
        }
    }

    pub fn recheck(&self, home: &Path, paths: &WorkPaths, id: &WorkId, nonce: &str) -> Result<()> {
        validate_paths(home, paths, id)?;
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        {
            self.inner.recheck(
                home,
                paths,
                &OwnerMarker::new(id, nonce, PathKind::Workspace),
                &OwnerMarker::new(id, nonce, PathKind::TrustedState),
            )
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
        {
            let _ = (home, paths, id, nonce);
            Err(WorkStoreError::UnsupportedPublication)
        }
    }
}

/// Prepare both owned directories without changing the work's database state.
/// `nonce` must be the trusted host's persisted owner nonce for this work.
pub fn prepare_work_paths(
    home: &Path,
    paths: &WorkPaths,
    id: &WorkId,
    nonce: &str,
    create_missing: bool,
) -> Result<PreparedWorkPaths> {
    validate_paths(home, paths, id)?;
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    {
        Ok(PreparedWorkPaths {
            inner: provision_filesystem(
                home,
                paths,
                &OwnerMarker::new(id, nonce, PathKind::Workspace),
                &OwnerMarker::new(id, nonce, PathKind::TrustedState),
                create_missing,
            )?,
        })
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        let _ = (home, paths, id, nonce, create_missing);
        Err(WorkStoreError::UnsupportedPublication)
    }
}

fn validate_paths(home: &Path, paths: &WorkPaths, id: &WorkId) -> Result<()> {
    if home.canonicalize().ok().as_deref() != Some(home) {
        return Err(WorkStoreError::UnsafePath(home.to_path_buf()));
    }
    let expected_workspace = home.join("workspace").join(id.as_str());
    if paths.workspace != expected_workspace {
        return Err(WorkStoreError::UnsafePath(paths.workspace.clone()));
    }
    let expected_state = home.join("state").join("engagements").join(id.as_str());
    if paths.trusted_state != expected_state {
        return Err(WorkStoreError::UnsafePath(paths.trusted_state.clone()));
    }
    Ok(())
}
