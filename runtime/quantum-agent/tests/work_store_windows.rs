#![cfg(windows)]

use std::{fs, path::Path, process::Command};

use decepticon_quantum_runtime::work_store::{WorkState, WorkStore, WorkStoreError};

fn junction(link: &Path, target: &Path) {
    let command = format!("mklink /J \"{}\" \"{}\"", link.display(), target.display());
    assert!(
        Command::new("cmd.exe")
            .args(["/C", &command])
            .output()
            .unwrap()
            .status
            .success()
    );
}

#[tokio::test]
async fn occupied_final_path_is_not_adopted_or_replaced() {
    let root = tempfile::tempdir().unwrap();
    let store = WorkStore::open(root.path()).await.unwrap();
    let work = store
        .create_from_first_message("windows-occupied", "example.com")
        .await
        .unwrap();
    let paths = store.paths(&work.id).await.unwrap().unwrap();
    fs::create_dir_all(&paths.workspace).unwrap();
    assert!(matches!(
        store.provision(&work.id).await,
        Err(WorkStoreError::UnsafePath(_))
    ));
    assert_eq!(
        store.get(&work.id).await.unwrap().unwrap().state,
        WorkState::NeedsAttention
    );
    assert!(paths.workspace.is_dir());
}

#[tokio::test]
async fn junction_final_path_is_rejected() {
    let root = tempfile::tempdir().unwrap();
    let store = WorkStore::open(root.path()).await.unwrap();
    let work = store
        .create_from_first_message("windows-final-junction", "example.com")
        .await
        .unwrap();
    let paths = store.paths(&work.id).await.unwrap().unwrap();
    fs::create_dir_all(paths.workspace.parent().unwrap()).unwrap();
    let target = root.path().join("target");
    fs::create_dir(&target).unwrap();
    junction(&paths.workspace, &target);
    assert!(matches!(
        store.provision(&work.id).await,
        Err(WorkStoreError::UnsafePath(_))
    ));
    assert_eq!(
        store.get(&work.id).await.unwrap().unwrap().state,
        WorkState::NeedsAttention
    );
    assert!(target.read_dir().unwrap().next().is_none());
}

#[tokio::test]
async fn junction_workspace_parent_is_rejected_without_writing_through_it() {
    let root = tempfile::tempdir().unwrap();
    let store = WorkStore::open(root.path()).await.unwrap();
    let work = store
        .create_from_first_message("windows-parent-junction", "example.com")
        .await
        .unwrap();
    let target = root.path().join("alternate");
    fs::create_dir(&target).unwrap();
    junction(&root.path().join("workspace"), &target);
    assert!(matches!(
        store.provision(&work.id).await,
        Err(WorkStoreError::UnsafePath(_))
    ));
    assert_eq!(
        store.get(&work.id).await.unwrap().unwrap().state,
        WorkState::NeedsAttention
    );
    assert!(target.read_dir().unwrap().next().is_none());
}
