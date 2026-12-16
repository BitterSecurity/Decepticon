use std::{
    fs::File,
    io::{Read, Write},
    os::unix::fs::MetadataExt,
    path::Path,
};

#[cfg(test)]
use std::fs;

use rustix::{
    fs::{AtFlags, Mode, OFlags, RenameFlags, fchmod, mkdirat, openat, renameat_with, unlinkat},
    io::Errno,
};
use uuid::Uuid;

use super::{OwnerMarker, Result, WorkPaths, WorkStoreError};

const MARKER_NAME: &str = ".decepticon-work.json";
const MAX_MARKER_BYTES: u64 = 4096;
const DIRECTORY_FLAGS: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW);

pub(super) struct PublishedWorkPaths {
    home: File,
    workspace_parent: File,
    state: File,
    trusted_parent: File,
    workspace: File,
    trusted_state: File,
}

impl PublishedWorkPaths {
    pub(super) fn verify_roe(&self, _paths: &WorkPaths, bytes: &[u8]) -> Result<()> {
        let plan = open_child_directory(&self.workspace, "plan", Path::new("plan"))?;
        let fd = openat(
            &plan,
            "roe.json",
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK,
            Mode::empty(),
        )
        .map_err(|_| WorkStoreError::NeedsAttention)?;
        let mut file = File::from(fd);
        let metadata = file.metadata()?;
        if !metadata.is_file() || metadata.len() != bytes.len() as u64 {
            return Err(WorkStoreError::NeedsAttention);
        }
        let mut actual = Vec::new();
        file.take(bytes.len() as u64 + 1).read_to_end(&mut actual)?;
        if actual != bytes {
            return Err(WorkStoreError::NeedsAttention);
        }
        Ok(())
    }

    pub(super) fn publish_roe(&self, _paths: &WorkPaths, bytes: &[u8]) -> Result<()> {
        match mkdirat(&self.workspace, "plan", Mode::from_raw_mode(0o700)) {
            Ok(()) => self.workspace.sync_all()?,
            Err(Errno::EXIST) => {}
            Err(error) => return Err(to_io(error)),
        }
        let plan = open_child_directory(&self.workspace, "plan", Path::new("plan"))?;
        check_parent(&plan, Path::new("plan"))?;
        match openat(
            &plan,
            "roe.json",
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW,
            Mode::from_raw_mode(0o600),
        ) {
            Ok(fd) => {
                let mut file = File::from(fd);
                file.write_all(bytes)?;
                file.sync_all()?;
                plan.sync_all()?;
            }
            Err(Errno::EXIST) => {}
            Err(error) => return Err(to_io(error)),
        }
        let fd = openat(
            &plan,
            "roe.json",
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK,
            Mode::empty(),
        )
        .map_err(|_| WorkStoreError::NeedsAttention)?;
        let mut file = File::from(fd);
        let metadata = file.metadata()?;
        if !metadata.is_file() || metadata.len() != bytes.len() as u64 {
            return Err(WorkStoreError::NeedsAttention);
        }
        let mut actual = Vec::new();
        file.take(bytes.len() as u64 + 1).read_to_end(&mut actual)?;
        if actual != bytes {
            return Err(WorkStoreError::NeedsAttention);
        }
        Ok(())
    }

    pub(super) fn recheck(
        &self,
        home_path: &Path,
        paths: &WorkPaths,
        workspace_marker: &OwnerMarker,
        state_marker: &OwnerMarker,
    ) -> Result<()> {
        let fresh_home = open_directory_path(home_path)?;
        same_directory(&self.home, &fresh_home, home_path)?;
        let fresh_workspace_parent = open_child_directory(&fresh_home, "workspace", home_path)?;
        same_directory(
            &self.workspace_parent,
            &fresh_workspace_parent,
            paths.workspace.parent().unwrap(),
        )?;
        let fresh_state = open_child_directory(&fresh_home, "state", home_path)?;
        same_directory(&self.state, &fresh_state, &home_path.join("state"))?;
        let fresh_trusted_parent =
            open_child_directory(&fresh_state, "engagements", &home_path.join("state"))?;
        same_directory(
            &self.trusted_parent,
            &fresh_trusted_parent,
            paths.trusted_state.parent().unwrap(),
        )?;
        let fresh_workspace =
            verify_child(&fresh_workspace_parent, &paths.workspace, workspace_marker)?;
        same_directory(&self.workspace, &fresh_workspace, &paths.workspace)?;
        let fresh_trusted =
            verify_child(&fresh_trusted_parent, &paths.trusted_state, state_marker)?;
        same_directory(&self.trusted_state, &fresh_trusted, &paths.trusted_state)?;
        Ok(())
    }
}

pub(super) fn provision_filesystem(
    home_path: &Path,
    paths: &WorkPaths,
    workspace_marker: &OwnerMarker,
    state_marker: &OwnerMarker,
    create_missing: bool,
) -> Result<PublishedWorkPaths> {
    let home = open_directory_path(home_path)?;
    check_parent(&home, home_path)?;
    // Compatibility: the Go launcher may already own workspace at mode 0755.
    // Creation is relative to the held home handle so a swapped pathname is
    // never followed to create a directory elsewhere.
    if create_missing {
        match mkdirat(&home, "workspace", Mode::from_raw_mode(0o700)) {
            Ok(()) => home.sync_all()?,
            Err(Errno::EXIST) => {}
            Err(error) => return Err(to_io(error)),
        }
    }
    let workspace_parent = open_child_directory(&home, "workspace", home_path)?;
    let state = open_child_directory(&home, "state", home_path)?;
    let trusted_parent = open_child_directory(&state, "engagements", &home_path.join("state"))?;
    check_parent(&workspace_parent, paths.workspace.parent().unwrap())?;
    check_parent(&state, &home_path.join("state"))?;
    check_parent(&trusted_parent, paths.trusted_state.parent().unwrap())?;
    let workspace = publish_or_verify(
        &workspace_parent,
        &paths.workspace,
        workspace_marker,
        create_missing,
    )?;
    let trusted_state = publish_or_verify(
        &trusted_parent,
        &paths.trusted_state,
        state_marker,
        create_missing,
    )?;
    Ok(PublishedWorkPaths {
        home,
        workspace_parent,
        state,
        trusted_parent,
        workspace,
        trusted_state,
    })
}

fn open_directory_path(path: &Path) -> Result<File> {
    // The home path was canonicalized by WorkStore::open. Reopening it here is
    // paired with the final inode comparison before the state transition.
    let fd = rustix::fs::open(path, DIRECTORY_FLAGS, Mode::empty())
        .map_err(|_| WorkStoreError::UnsafePath(path.to_path_buf()))?;
    Ok(File::from(fd))
}

fn open_child_directory(parent: &File, name: &str, parent_path: &Path) -> Result<File> {
    let fd = openat(parent, name, DIRECTORY_FLAGS, Mode::empty())
        .map_err(|_| WorkStoreError::UnsafePath(parent_path.join(name)))?;
    Ok(File::from(fd))
}

fn check_parent(directory: &File, path: &Path) -> Result<()> {
    let metadata = directory.metadata()?;
    if !metadata.is_dir()
        || metadata.uid() != rustix::process::geteuid().as_raw()
        || metadata.mode() & 0o022 != 0
    {
        return Err(WorkStoreError::UnsafePath(path.to_path_buf()));
    }
    Ok(())
}

fn same_directory(held: &File, fresh: &File, path: &Path) -> Result<()> {
    let old = held.metadata()?;
    let new = fresh.metadata()?;
    if old.dev() != new.dev() || old.ino() != new.ino() {
        return Err(WorkStoreError::UnsafePath(path.to_path_buf()));
    }
    check_parent(fresh, path)
}

fn publish_or_verify(
    parent: &File,
    path: &Path,
    expected: &OwnerMarker,
    create_missing: bool,
) -> Result<File> {
    let name = path
        .file_name()
        .ok_or_else(|| WorkStoreError::UnsafePath(path.to_path_buf()))?;
    match openat(parent, name, DIRECTORY_FLAGS, Mode::empty()) {
        Ok(fd) => return verify_opened(File::from(fd), path, expected),
        Err(Errno::NOENT) if create_missing => {}
        Err(_) => return Err(WorkStoreError::UnsafePath(path.to_path_buf())),
    }
    let stage_name = format!(".creating-{}-{}", expected.work_id, Uuid::new_v4());
    mkdirat(parent, stage_name.as_str(), Mode::from_raw_mode(0o700)).map_err(to_io)?;
    let stage = open_child_directory(parent, &stage_name, path.parent().unwrap())?;
    fchmod(&stage, Mode::from_raw_mode(0o700)).map_err(to_io)?;
    let marker_fd = openat(
        &stage,
        MARKER_NAME,
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW,
        Mode::from_raw_mode(0o600),
    )
    .map_err(to_io)?;
    fchmod(&marker_fd, Mode::from_raw_mode(0o600)).map_err(to_io)?;
    let mut marker = File::from(marker_fd);
    marker.write_all(&serde_json::to_vec(expected).map_err(|_| {
        WorkStoreError::InvalidStoredState("cannot serialize work marker".into())
    })?)?;
    marker.sync_all()?;
    stage.sync_all()?;
    match rename_no_replace(
        parent,
        &stage_name,
        name.to_str()
            .ok_or_else(|| WorkStoreError::UnsafePath(path.to_path_buf()))?,
    ) {
        Ok(()) => {}
        Err(WorkStoreError::Io(error)) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            let existing = verify_child(parent, path, expected)?;
            let _ = unlinkat(&stage, MARKER_NAME, AtFlags::empty());
            let _ = unlinkat(parent, stage_name.as_str(), AtFlags::REMOVEDIR);
            return Ok(existing);
        }
        Err(error) => return Err(error),
    }
    verify_child(parent, path, expected)
}

fn rename_no_replace(parent: &File, stage: &str, final_name: &str) -> Result<()> {
    renameat_with(parent, stage, parent, final_name, RenameFlags::NOREPLACE).map_err(|error| {
        if error == Errno::NOSYS || error == Errno::INVAL {
            WorkStoreError::UnsupportedPublication
        } else {
            WorkStoreError::Io(std::io::Error::from_raw_os_error(error.raw_os_error()))
        }
    })?;
    parent.sync_all()?;
    Ok(())
}

fn verify_child(parent: &File, path: &Path, expected: &OwnerMarker) -> Result<File> {
    let name = path
        .file_name()
        .ok_or_else(|| WorkStoreError::UnsafePath(path.to_path_buf()))?;
    let fd = openat(parent, name, DIRECTORY_FLAGS, Mode::empty())
        .map_err(|_| WorkStoreError::UnsafePath(path.to_path_buf()))?;
    verify_opened(File::from(fd), path, expected)
}

fn verify_opened(directory: File, path: &Path, expected: &OwnerMarker) -> Result<File> {
    let metadata = directory.metadata()?;
    if metadata.uid() != rustix::process::geteuid().as_raw() || metadata.mode() & 0o7777 != 0o700 {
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
        || metadata.uid() != rustix::process::geteuid().as_raw()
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
    Ok(directory)
}

fn to_io(error: Errno) -> WorkStoreError {
    WorkStoreError::Io(std::io::Error::from_raw_os_error(error.raw_os_error()))
}

#[cfg(test)]
pub(super) fn publish_first_path_for_test(paths: &WorkPaths, marker: &OwnerMarker) -> Result<()> {
    let home_path = paths.workspace.parent().and_then(Path::parent).unwrap();
    let home = open_directory_path(home_path)?;
    check_parent(&home, home_path)?;
    match mkdirat(&home, "workspace", Mode::from_raw_mode(0o700)) {
        Ok(()) => home.sync_all()?,
        Err(Errno::EXIST) => {}
        Err(error) => return Err(to_io(error)),
    }
    let parent = open_child_directory(&home, "workspace", home_path)?;
    publish_or_verify(&parent, &paths.workspace, marker, true)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::work_store::{WorkState, WorkStore};
    use std::os::unix::fs::symlink;

    #[test]
    fn atomic_publication_does_not_replace_an_existing_empty_directory() {
        let root = tempfile::tempdir().unwrap();
        let parent = open_directory_path(root.path()).unwrap();
        fs::create_dir(root.path().join("stage")).unwrap();
        fs::create_dir(root.path().join("final")).unwrap();
        let result = rename_no_replace(&parent, "stage", "final");
        assert!(
            matches!(result, Err(WorkStoreError::Io(ref error)) if error.kind() == std::io::ErrorKind::AlreadyExists)
        );
        assert!(root.path().join("stage").is_dir());
        assert!(root.path().join("final").is_dir());
    }

    #[tokio::test]
    async fn substituted_parent_fails_recheck_and_requires_attention() {
        let root = tempfile::tempdir().unwrap();
        let store = WorkStore::open(root.path()).await.unwrap();
        let work = store
            .create_from_first_message("parent-swap", "example.com")
            .await
            .unwrap();
        let paths = store.paths(&work.id).await.unwrap().unwrap();
        let nonce: String = sqlx::query_scalar("SELECT owner_nonce FROM works WHERE id = ?")
            .bind(work.id.as_str())
            .fetch_one(&store.pool)
            .await
            .unwrap();
        let workspace_marker =
            OwnerMarker::new(&work.id, &nonce, super::super::PathKind::Workspace);
        let state_marker = OwnerMarker::new(&work.id, &nonce, super::super::PathKind::TrustedState);
        let published =
            provision_filesystem(root.path(), &paths, &workspace_marker, &state_marker, true)
                .unwrap();
        let original = root.path().join("workspace");
        let moved = root.path().join("workspace-moved");
        let alternate = root.path().join("alternate");
        fs::create_dir(&alternate).unwrap();
        fs::rename(&original, &moved).unwrap();
        symlink(&alternate, &original).unwrap();
        assert!(matches!(
            published.recheck(root.path(), &paths, &workspace_marker, &state_marker),
            Err(WorkStoreError::UnsafePath(_))
        ));
        assert!(matches!(
            store.provision(&work.id).await,
            Err(WorkStoreError::UnsafePath(_))
        ));
        assert_eq!(
            store.get(&work.id).await.unwrap().unwrap().state,
            WorkState::NeedsAttention
        );
        assert!(alternate.read_dir().unwrap().next().is_none());
    }
}
