#![cfg(windows)]

use std::{fs, path::Path, process::Command};

use decepticon_quantum_runtime::work_store::{WorkState, WorkStore, WorkStoreError};

fn junction(link: &Path, target: &Path) {
    let output = Command::new("cmd.exe")
        .args(["/C", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .current_dir(target.parent().unwrap())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "mklink /J {} {}: stdout={:?}, stderr={:?}",
        link.display(),
        target.display(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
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
    junction(
        &root.path().join("workspace").join(work.id.as_str()),
        &target,
    );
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
