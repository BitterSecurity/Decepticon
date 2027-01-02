#![cfg(any(target_os = "linux", target_os = "macos"))]

use std::path::PathBuf;

use decepticon_quantum_runtime::work_store::{
    WorkStore, WorkStoreError, provisioning::prepare_work_paths,
};

fn canonical_home(root: &tempfile::TempDir) -> PathBuf {
    root.path().canonicalize().unwrap()
}

#[tokio::test]
async fn publishes_owned_paths_and_rejects_substituted_parent() {
    let root = tempfile::tempdir().unwrap();
    let home = canonical_home(&root);
    let store = WorkStore::open(&home).await.unwrap();
    let work = store
        .create_from_first_message("publish", "example.test")
        .await
        .unwrap();
    let paths = store.paths(&work.id).await.unwrap().unwrap();
    let nonce = uuid::Uuid::new_v4().to_string();
    let prepared = prepare_work_paths(&home, &paths, &work.id, &nonce, true).unwrap();
    prepared.recheck(&home, &paths, &work.id, &nonce).unwrap();
    assert!(matches!(
        prepare_work_paths(&home, &paths, &work.id, "wrong", false),
        Err(WorkStoreError::UnsafePath(_))
    ));
    std::fs::rename(home.join("workspace"), home.join("moved")).unwrap();
    std::os::unix::fs::symlink(home.join("state"), home.join("workspace")).unwrap();
    assert!(matches!(
        prepared.recheck(&home, &paths, &work.id, &nonce),
        Err(WorkStoreError::UnsafePath(_))
    ));
}

#[tokio::test]
async fn never_adopts_an_unmarked_existing_directory() {
    let root = tempfile::tempdir().unwrap();
    let home = canonical_home(&root);
    let store = WorkStore::open(&home).await.unwrap();
    let work = store
        .create_from_first_message("conflict", "example.test")
        .await
        .unwrap();
    let paths = store.paths(&work.id).await.unwrap().unwrap();
    std::fs::create_dir_all(&paths.workspace).unwrap();
    assert!(matches!(
        prepare_work_paths(
            &home,
            &paths,
            &work.id,
            &uuid::Uuid::new_v4().to_string(),
            true
        ),
        Err(WorkStoreError::UnsafePath(_))
    ));
    assert!(paths.workspace.is_dir());
}

#[tokio::test]
async fn rejects_paths_outside_the_canonical_work_layout() {
    let root = tempfile::tempdir().unwrap();
    let home = canonical_home(&root);
    let store = WorkStore::open(&home).await.unwrap();
    let work = store
        .create_from_first_message("foreign-path", "example.test")
        .await
        .unwrap();
    let paths = store.paths(&work.id).await.unwrap().unwrap();
    let nonce = uuid::Uuid::new_v4().to_string();
    let mut foreign = paths.clone();
    foreign.workspace = home.join("other").join(work.id.as_str());
    assert!(matches!(
        prepare_work_paths(&home, &foreign, &work.id, &nonce, true),
        Err(WorkStoreError::UnsafePath(_))
    ));
    let prepared = prepare_work_paths(&home, &paths, &work.id, &nonce, true).unwrap();
    assert!(matches!(
        prepared.recheck(&home, &foreign, &work.id, &nonce),
        Err(WorkStoreError::UnsafePath(_))
    ));
    foreign = paths.clone();
    foreign.trusted_state = home.join("other").join(work.id.as_str());
    assert!(matches!(
        prepare_work_paths(&home, &foreign, &work.id, &nonce, false),
        Err(WorkStoreError::UnsafePath(_))
    ));
}

#[tokio::test]
async fn verification_mode_never_creates_workspace_parent() {
    let root = tempfile::tempdir().unwrap();
    let home = canonical_home(&root);
    let store = WorkStore::open(&home).await.unwrap();
    let work = store
        .create_from_first_message("verify-only", "example.test")
        .await
        .unwrap();
    let paths = store.paths(&work.id).await.unwrap().unwrap();
    assert!(!home.join("workspace").exists());
    assert!(
        prepare_work_paths(
            &home,
            &paths,
            &work.id,
            &uuid::Uuid::new_v4().to_string(),
            false
        )
        .is_err()
    );
    assert!(!home.join("workspace").exists());
}
