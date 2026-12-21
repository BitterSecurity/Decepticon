use std::{
    ffi::c_void,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    mem::size_of,
    os::windows::{ffi::OsStrExt, io::AsRawHandle},
    path::Path,
};

use uuid::Uuid;
use windows_sys::Win32::{
    Foundation::{ERROR_ALREADY_EXISTS, ERROR_FILE_EXISTS, GetLastError},
    Storage::FileSystem::{
        DELETE, FILE_APPEND_DATA, FILE_DISPOSITION_INFO, FILE_READ_ATTRIBUTES, FILE_RENAME_INFO,
        FILE_RENAME_INFO_0, FileDispositionInfo, FileRenameInfo, SetFileInformationByHandle,
    },
};

use super::{OwnerMarker, Result, WorkPaths, WorkStoreError};
#[cfg(test)]
use crate::work_store::windows_security::ensure_directory;
use crate::work_store::windows_security::{
    READ_ACCESS, ensure_directory_held, identity, open_chain, open_handle, open_rename_file_handle,
    open_rename_handle, protect_path, same_chain, verify_private_path,
};

const MARKER_NAME: &str = ".decepticon-work.json";
const MAX_MARKER_BYTES: u64 = 4096;

enum RenameOutcome {
    Published,
    Occupied,
}

struct PendingFile {
    handle: File,
    active: bool,
}

impl PendingFile {
    fn handle(&self) -> &File {
        &self.handle
    }

    fn remove(&mut self) -> Result<()> {
        if self.active {
            mark_delete(&self.handle)?;
            self.active = false;
        }
        Ok(())
    }

    fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for PendingFile {
    fn drop(&mut self) {
        if self.active {
            let _ = mark_delete(&self.handle);
        }
    }
}

pub(super) struct PublishedWorkPaths {
    workspace_chain: Vec<File>,
    trusted_chain: Vec<File>,
}

impl PublishedWorkPaths {
    pub(super) fn verify_roe(&self, paths: &WorkPaths, bytes: &[u8]) -> Result<()> {
        let plan_path = paths.workspace.join("plan");
        let plan_chain = open_chain(&plan_path)?;
        let final_path = plan_path.join("roe.json");
        let file = verify_private_path(&final_path, false)?;
        if file.metadata()?.len() != bytes.len() as u64 {
            return Err(WorkStoreError::NeedsAttention);
        }
        let mut actual = Vec::new();
        file.take((bytes.len() as u64).saturating_add(1))
            .read_to_end(&mut actual)?;
        if actual != bytes {
            return Err(WorkStoreError::NeedsAttention);
        }
        same_chain(&plan_chain, &plan_path)?;
        Ok(())
    }

    pub(super) fn publish_roe(&self, paths: &WorkPaths, bytes: &[u8]) -> Result<()> {
        let plan_path = paths.workspace.join("plan");
        let plan_chain = ensure_directory_held(&plan_path, true)?;
        let plan = plan_chain
            .last()
            .ok_or_else(|| WorkStoreError::UnsafePath(plan_path.clone()))?;
        let final_path = plan_path.join("roe.json");
        if fs::symlink_metadata(&final_path)
            .is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
        {
            let stage = paths.trusted_state.join(format!(".roe-{}", Uuid::new_v4()));
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&stage)?;
            let cleanup = match open_rename_file_handle(&stage, DELETE | FILE_READ_ATTRIBUTES) {
                Ok(handle) => handle,
                Err(error) => {
                    drop(file);
                    let _ = fs::remove_file(&stage);
                    return Err(error);
                }
            };
            let mut pending = PendingFile {
                handle: cleanup,
                active: true,
            };
            let held = protect_path(&stage, false)?;
            file.write_all(bytes)?;
            file.sync_all()?;
            let stage_id = identity(pending.handle())?;
            drop(file);
            drop(held);
            match rename_file_no_replace(&stage, pending.handle(), plan, &final_path, stage_id)? {
                RenameOutcome::Published => pending.disarm(),
                RenameOutcome::Occupied => pending.remove()?,
            }
        }
        let guard = verify_private_path(&final_path, false)?;
        if guard.metadata()?.len() != bytes.len() as u64 {
            return Err(WorkStoreError::NeedsAttention);
        }
        let actual = fs::read(&final_path)?;
        if actual != bytes {
            return Err(WorkStoreError::NeedsAttention);
        }
        same_chain(&plan_chain, &plan_path)?;
        Ok(())
    }

    pub(super) fn recheck(
        &self,
        home: &Path,
        paths: &WorkPaths,
        workspace_marker: &OwnerMarker,
        state_marker: &OwnerMarker,
    ) -> Result<()> {
        same_chain(&self.workspace_chain, &paths.workspace)?;
        same_chain(&self.trusted_chain, &paths.trusted_state)?;
        let _home_chain = open_chain(home)?;
        verify_child(&paths.workspace, workspace_marker)?;
        verify_child(&paths.trusted_state, state_marker)?;
        Ok(())
    }
}

fn rename_file_no_replace(
    stage: &Path,
    stage_handle: &File,
    plan: &File,
    final_path: &Path,
    expected: (u64, [u8; 16]),
) -> Result<RenameOutcome> {
    if identity(stage_handle)? != expected {
        return Err(WorkStoreError::UnsafePath(stage.to_path_buf()));
    }
    let final_parent = final_path
        .parent()
        .ok_or_else(|| WorkStoreError::UnsafePath(final_path.to_path_buf()))?;
    let destination = open_handle(final_parent, true, READ_ACCESS)?;
    if identity(&destination)? != identity(plan)? {
        return Err(WorkStoreError::UnsafePath(final_parent.to_path_buf()));
    }
    let wide_name = final_path.as_os_str().encode_wide().collect::<Vec<_>>();
    let byte_count = wide_name.len() * size_of::<u16>();
    let byte_len = size_of::<FILE_RENAME_INFO>() + byte_count;
    let mut storage = vec![0usize; byte_len.div_ceil(size_of::<usize>())];
    let info = storage.as_mut_ptr() as *mut FILE_RENAME_INFO;
    // SAFETY: storage has space for the fixed header and the absolute UTF-16 name.
    unsafe {
        (*info).Anonymous = FILE_RENAME_INFO_0 {
            ReplaceIfExists: false,
        };
        (*info).RootDirectory = std::ptr::null_mut();
        (*info).FileNameLength = byte_count as u32;
        std::ptr::copy_nonoverlapping(
            wide_name.as_ptr(),
            (*info).FileName.as_mut_ptr(),
            wide_name.len(),
        );
        if SetFileInformationByHandle(
            stage_handle.as_raw_handle(),
            FileRenameInfo,
            info as *const c_void,
            byte_len as u32,
        ) == 0
        {
            let code = GetLastError();
            if code == ERROR_ALREADY_EXISTS || code == ERROR_FILE_EXISTS {
                return Ok(RenameOutcome::Occupied);
            }
            return Err(io::Error::from_raw_os_error(code as i32).into());
        }
    }
    Ok(RenameOutcome::Published)
}

fn mark_delete(handle: &File) -> Result<()> {
    let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
    // SAFETY: File owns a live handle, and disposition remains initialized at
    // the exact FILE_DISPOSITION_INFO size for the duration of the call.
    if unsafe {
        SetFileInformationByHandle(
            handle.as_raw_handle(),
            FileDispositionInfo,
            &disposition as *const FILE_DISPOSITION_INFO as *const c_void,
            size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error().into());
    }
    Ok(())
}

pub(super) fn provision_filesystem(
    home: &Path,
    paths: &WorkPaths,
    workspace_marker: &OwnerMarker,
    state_marker: &OwnerMarker,
    create_missing: bool,
) -> Result<PublishedWorkPaths> {
    let _home_chain = open_chain(home)?;
    let workspace_parent = paths
        .workspace
        .parent()
        .ok_or_else(|| WorkStoreError::UnsafePath(paths.workspace.clone()))?;
    let _workspace_parent = if create_missing {
        ensure_directory_held(workspace_parent, true)?
    } else {
        let held = match open_chain(workspace_parent) {
            Err(WorkStoreError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
                return Err(WorkStoreError::UnsafePath(workspace_parent.to_path_buf()));
            }
            result => result?,
        };
        verify_private_path(workspace_parent, true)?;
        held
    };
    let state = home.join("state");
    let trusted_parent = paths
        .trusted_state
        .parent()
        .ok_or_else(|| WorkStoreError::UnsafePath(paths.trusted_state.clone()))?;
    verify_private_path(&state, true)?;
    verify_private_path(trusted_parent, true)?;
    let _trusted_parent = open_chain(trusted_parent)?;
    publish_or_verify(&paths.workspace, workspace_marker, create_missing)?;
    publish_or_verify(&paths.trusted_state, state_marker, create_missing)?;
    Ok(PublishedWorkPaths {
        workspace_chain: open_chain(&paths.workspace)?,
        trusted_chain: open_chain(&paths.trusted_state)?,
    })
}

fn publish_or_verify(path: &Path, expected: &OwnerMarker, create_missing: bool) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| WorkStoreError::UnsafePath(path.to_path_buf()))?;
    let parent_chain = open_chain(parent)?;
    match open_handle(path, true, READ_ACCESS) {
        Ok(_) => return verify_child(path, expected).map(|_| ()),
        Err(WorkStoreError::Io(ref error))
            if error.kind() == io::ErrorKind::NotFound && create_missing => {}
        Err(_) => return Err(WorkStoreError::UnsafePath(path.to_path_buf())),
    }
    let stage = parent.join(format!(".creating-{}-{}", expected.work_id, Uuid::new_v4()));
    {
        let _held_stage = ensure_directory_held(&stage, true)?;
        let marker_path = stage.join(MARKER_NAME);
        let mut marker = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&marker_path)?;
        protect_path(&marker_path, false)?;
        marker.write_all(&serde_json::to_vec(expected).map_err(|_| {
            WorkStoreError::InvalidStoredState("cannot serialize work marker".into())
        })?)?;
        marker.sync_all()?;
    }
    let staged_identity = verify_child(&stage, expected)?;
    let parent_handle = parent_chain
        .last()
        .ok_or_else(|| WorkStoreError::UnsafePath(parent.to_path_buf()))?;
    match rename_no_replace(
        &stage,
        parent_handle,
        path.file_name()
            .ok_or_else(|| WorkStoreError::UnsafePath(path.to_path_buf()))?,
        staged_identity,
    ) {
        Ok(()) => {
            if verify_child(path, expected)? != staged_identity {
                return Err(WorkStoreError::UnsafePath(path.to_path_buf()));
            }
            Ok(())
        }
        Err(_) if fs::symlink_metadata(path).is_ok() => {
            let existing = verify_child(path, expected);
            let cleanup =
                fs::remove_file(stage.join(MARKER_NAME)).and_then(|()| fs::remove_dir(&stage));
            existing?;
            cleanup?;
            Ok(())
        }
        Err(error) => Err(error),
    }
}

fn rename_no_replace(
    stage: &Path,
    parent: &File,
    final_name: &std::ffi::OsStr,
    expected_identity: (u64, [u8; 16]),
) -> Result<()> {
    let stage_handle = open_rename_handle(stage, DELETE | FILE_READ_ATTRIBUTES)?;
    if identity(&stage_handle)? != expected_identity {
        return Err(WorkStoreError::UnsafePath(stage.to_path_buf()));
    }
    let parent_path = stage
        .parent()
        .ok_or_else(|| WorkStoreError::UnsafePath(stage.to_path_buf()))?;
    let destination = open_handle(parent_path, true, READ_ACCESS | FILE_APPEND_DATA)?;
    if identity(&destination)? != identity(parent)? {
        return Err(WorkStoreError::UnsafePath(parent_path.to_path_buf()));
    }
    let final_path = parent_path.join(final_name);
    let wide_name = final_path.as_os_str().encode_wide().collect::<Vec<_>>();
    let byte_count = wide_name.len() * size_of::<u16>();
    let byte_len = size_of::<FILE_RENAME_INFO>() + byte_count;
    let mut storage = vec![0usize; byte_len.div_ceil(size_of::<usize>())];
    let info = storage.as_mut_ptr() as *mut FILE_RENAME_INFO;
    // SAFETY: storage is usize-aligned and at least the struct plus filename bytes long.
    unsafe {
        (*info).Anonymous = FILE_RENAME_INFO_0 {
            ReplaceIfExists: false,
        };
        (*info).RootDirectory = std::ptr::null_mut();
        (*info).FileNameLength = byte_count as u32;
        std::ptr::copy_nonoverlapping(
            wide_name.as_ptr(),
            (*info).FileName.as_mut_ptr(),
            wide_name.len(),
        );
        if SetFileInformationByHandle(
            stage_handle.as_raw_handle(),
            FileRenameInfo,
            info as *const c_void,
            byte_len as u32,
        ) == 0
        {
            let code = GetLastError();
            if code == ERROR_ALREADY_EXISTS || code == ERROR_FILE_EXISTS {
                return Err(io::Error::from(io::ErrorKind::AlreadyExists).into());
            }
            return Err(io::Error::from_raw_os_error(code as i32).into());
        }
    }
    Ok(())
}

fn verify_child(path: &Path, expected: &OwnerMarker) -> Result<(u64, [u8; 16])> {
    let directory = verify_private_path(path, true)
        .map_err(|_| WorkStoreError::UnsafePath(path.to_path_buf()))?;
    let marker_path = path.join(MARKER_NAME);
    let marker = verify_private_path(&marker_path, false)
        .map_err(|_| WorkStoreError::UnsafePath(marker_path.clone()))?;
    let metadata = marker.metadata()?;
    if !metadata.is_file() || metadata.len() > MAX_MARKER_BYTES {
        return Err(WorkStoreError::UnsafePath(marker_path));
    }
    let mut content = Vec::with_capacity(metadata.len() as usize);
    marker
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
    identity(&directory)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::work_store::{WorkState, WorkStore};

    #[tokio::test]
    async fn native_paths_are_private_and_recoverable() {
        let root = tempfile::tempdir().unwrap();
        let store = WorkStore::open(root.path()).await.unwrap();
        let work = store
            .create_from_first_message("windows-1", "example.com")
            .await
            .unwrap();
        let ready = store.provision(&work.id).await.unwrap().unwrap();
        assert_eq!(ready.state, WorkState::Interviewing);
        let paths = store.paths(&work.id).await.unwrap().unwrap();
        verify_private_path(&paths.workspace, true).unwrap();
        verify_private_path(&paths.trusted_state, true).unwrap();
        verify_private_path(&root.path().join("state/engagements/index.sqlite"), false).unwrap();
        assert!(!paths.trusted_state.starts_with(&paths.workspace));
        let reopened = WorkStore::open(root.path()).await.unwrap();
        assert_eq!(
            reopened.provision(&work.id).await.unwrap().unwrap().state,
            WorkState::Interviewing
        );
    }

    #[tokio::test]
    async fn rename_primitive_does_not_replace_an_existing_directory() {
        let root = tempfile::tempdir().unwrap();
        let _store = WorkStore::open(root.path()).await.unwrap();
        let stage = root.path().join("stage");
        let final_path = root.path().join("final");
        ensure_directory(&stage).unwrap();
        ensure_directory(&final_path).unwrap();
        let source_id = identity(&open_handle(&stage, true, READ_ACCESS).unwrap()).unwrap();
        let final_id = identity(&open_handle(&final_path, true, READ_ACCESS).unwrap()).unwrap();
        let parent = open_chain(root.path()).unwrap();
        assert!(
            rename_no_replace(
                &stage,
                parent.last().unwrap(),
                final_path.file_name().unwrap(),
                source_id
            )
            .is_err()
        );
        assert_eq!(
            identity(&open_handle(&stage, true, READ_ACCESS).unwrap()).unwrap(),
            source_id
        );
        assert_eq!(
            identity(&open_handle(&final_path, true, READ_ACCESS).unwrap()).unwrap(),
            final_id
        );
    }

    #[tokio::test]
    async fn roe_file_collision_keeps_destination_and_removes_stage() {
        let root = tempfile::tempdir().unwrap();
        let store = WorkStore::open(root.path()).await.unwrap();
        let work = store
            .create_from_first_message("windows-roe-collision", "example.com")
            .await
            .unwrap();
        store.provision(&work.id).await.unwrap();
        let paths = store.paths(&work.id).await.unwrap().unwrap();
        let plan_path = paths.workspace.join("plan");
        let plan_chain = ensure_directory_held(&plan_path, true).unwrap();
        let plan = plan_chain.last().unwrap();
        let final_path = plan_path.join("roe.json");
        fs::write(&final_path, b"existing").unwrap();
        protect_path(&final_path, false).unwrap();

        let stage = paths.trusted_state.join(".roe-deterministic-collision");
        fs::write(&stage, b"candidate").unwrap();
        protect_path(&stage, false).unwrap();
        let handle = open_rename_file_handle(&stage, DELETE | FILE_READ_ATTRIBUTES).unwrap();
        let expected = identity(&handle).unwrap();
        let mut pending = PendingFile {
            handle,
            active: true,
        };
        let outcome =
            rename_file_no_replace(&stage, pending.handle(), plan, &final_path, expected).unwrap();
        assert!(matches!(outcome, RenameOutcome::Occupied));
        pending.remove().unwrap();
        drop(pending);

        assert_eq!(fs::read(&final_path).unwrap(), b"existing");
        assert!(!stage.exists());
    }
}
