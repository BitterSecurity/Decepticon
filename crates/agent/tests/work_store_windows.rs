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

#[tokio::test]
async fn missing_workspace_marker_requires_attention_on_reopen() {
    let root = tempfile::tempdir().unwrap();
    let store = WorkStore::open(root.path()).await.unwrap();
    let work = store
        .create_from_first_message("windows-missing-marker", "example.com")
        .await
        .unwrap();
    store.provision(&work.id).await.unwrap().unwrap();
    let paths = store.paths(&work.id).await.unwrap().unwrap();
    fs::remove_file(paths.workspace.join(".decepticon-work.json")).unwrap();
    drop(store);
    let reopened = WorkStore::open(root.path()).await.unwrap();

    assert!(matches!(
        reopened.provision(&work.id).await,
        Err(WorkStoreError::UnsafePath(path)) if path.ends_with(".decepticon-work.json")
    ));
    assert_eq!(
        reopened.get(&work.id).await.unwrap().unwrap().state,
        WorkState::NeedsAttention
    );
}

#[tokio::test]
async fn verifying_existing_work_does_not_recreate_deleted_workspace_parent() {
    let root = tempfile::tempdir().unwrap();
    let store = WorkStore::open(root.path()).await.unwrap();
    let work = store
        .create_from_first_message("windows-deleted-parent", "example.com")
        .await
        .unwrap();
    store.provision(&work.id).await.unwrap().unwrap();
    let paths = store.paths(&work.id).await.unwrap().unwrap();
    fs::remove_file(paths.workspace.join(".decepticon-work.json")).unwrap();
    fs::remove_dir(&paths.workspace).unwrap();
    let workspace_parent = paths.workspace.parent().unwrap();
    fs::remove_dir(workspace_parent).unwrap();

    assert!(matches!(
        store.provision(&work.id).await,
        Err(WorkStoreError::UnsafePath(_))
    ));
    assert!(!workspace_parent.exists());
    assert_eq!(
        store.get(&work.id).await.unwrap().unwrap().state,
        WorkState::NeedsAttention
    );
}

#[tokio::test]
async fn separate_works_keep_distinct_paths_and_markers_after_reopen() {
    let root = tempfile::tempdir().unwrap();
    let store = WorkStore::open(root.path()).await.unwrap();
    let first = store
        .create_from_first_message("windows-first", "first.example")
        .await
        .unwrap();
    let second = store
        .create_from_first_message("windows-second", "second.example")
        .await
        .unwrap();
    let first_paths = store.paths(&first.id).await.unwrap().unwrap();
    let second_paths = store.paths(&second.id).await.unwrap().unwrap();
    assert_ne!(first_paths.workspace, second_paths.workspace);
    assert_ne!(first_paths.trusted_state, second_paths.trusted_state);
    store.provision(&first.id).await.unwrap().unwrap();
    store.provision(&second.id).await.unwrap().unwrap();

    let first_marker = fs::read(first_paths.workspace.join(".decepticon-work.json")).unwrap();
    let second_marker_path = second_paths.workspace.join(".decepticon-work.json");
    let second_marker = fs::read(&second_marker_path).unwrap();
    let first_json: serde_json::Value = serde_json::from_slice(&first_marker).unwrap();
    let second_json: serde_json::Value = serde_json::from_slice(&second_marker).unwrap();
    assert_eq!(first_json["work_id"], first.id.as_str());
    assert_eq!(second_json["work_id"], second.id.as_str());
    assert_ne!(first_marker, second_marker);

    drop(store);
    let reopened = WorkStore::open(root.path()).await.unwrap();
    assert_eq!(
        reopened.provision(&first.id).await.unwrap().unwrap().state,
        WorkState::Interviewing
    );
    assert_eq!(fs::read(&second_marker_path).unwrap(), second_marker);
    assert_eq!(
        reopened.provision(&second.id).await.unwrap().unwrap().state,
        WorkState::Interviewing
    );
}
