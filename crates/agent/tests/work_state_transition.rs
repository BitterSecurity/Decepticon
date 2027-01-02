#![cfg(target_os = "linux")]

use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
};

use decepticon_quantum_runtime::work_store::provisioning::prepare_work_paths;
use decepticon_quantum_runtime::work_store::{WorkState, WorkStore, WorkStoreError};

#[tokio::test]
async fn provision_publishes_separate_private_paths_and_survives_reopen() {
    let home = tempfile::tempdir().unwrap();
    let workspace_root = home.path().join("workspace");
    fs::create_dir(&workspace_root).unwrap();
    fs::set_permissions(&workspace_root, fs::Permissions::from_mode(0o755)).unwrap();
    let store = WorkStore::open(home.path()).await.unwrap();
    let work = store
        .create_from_first_message("first", "example.test")
        .await
        .unwrap();
    let ready = store.provision(&work.id).await.unwrap().unwrap();
    assert_eq!(ready.state, WorkState::Interviewing);
    let paths = store.paths(&work.id).await.unwrap().unwrap();
    assert_eq!(
        fs::metadata(&workspace_root).unwrap().permissions().mode() & 0o777,
        0o755
    );
    assert_eq!(
        fs::metadata(&paths.workspace).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(
        fs::metadata(&paths.trusted_state)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    assert!(!paths.trusted_state.starts_with(&paths.workspace));
    drop(store);
    let reopened = WorkStore::open(home.path()).await.unwrap();
    assert_eq!(
        reopened.provision(&work.id).await.unwrap().unwrap().state,
        WorkState::Interviewing
    );
    assert_eq!(
        reopened
            .first_message(&work.id)
            .await
            .unwrap()
            .unwrap()
            .content,
        "example.test"
    );
}

#[tokio::test]
async fn interrupted_publication_resumes_only_with_the_same_owner_marker() {
    let home = tempfile::tempdir().unwrap();
    let store = WorkStore::open(home.path()).await.unwrap();
    let work = store
        .create_from_first_message("partial", "example.test")
        .await
        .unwrap();
    let paths = store.paths(&work.id).await.unwrap().unwrap();
    let database = home.path().join("state/engagements/index.sqlite");
    let pool = sqlx::SqlitePool::connect(&format!("sqlite://{}", database.display()))
        .await
        .unwrap();
    let nonce: String = sqlx::query_scalar("SELECT owner_nonce FROM works WHERE id = ?")
        .bind(work.id.as_str())
        .fetch_one(&pool)
        .await
        .unwrap();
    pool.close().await;
    let prepared = prepare_work_paths(home.path(), &paths, &work.id, &nonce, true).unwrap();
    prepared
        .recheck(home.path(), &paths, &work.id, &nonce)
        .unwrap();
    fs::remove_dir_all(&paths.trusted_state).unwrap();
    assert_eq!(
        store.get(&work.id).await.unwrap().unwrap().state,
        WorkState::Provisioning
    );
    drop(store);
    let reopened = WorkStore::open(home.path()).await.unwrap();
    assert_eq!(
        reopened.provision(&work.id).await.unwrap().unwrap().state,
        WorkState::Interviewing
    );
    assert!(paths.trusted_state.exists());
}

#[tokio::test]
async fn foreign_final_paths_quarantine_without_replacement() {
    let home = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let store = WorkStore::open(home.path()).await.unwrap();
    let work = store
        .create_from_first_message("occupied", "example.test")
        .await
        .unwrap();
    let paths = store.paths(&work.id).await.unwrap().unwrap();
    fs::create_dir_all(&paths.workspace).unwrap();
    assert!(matches!(
        store.provision(&work.id).await,
        Err(WorkStoreError::UnsafePath(_))
    ));
    assert!(fs::read_dir(&paths.workspace).unwrap().next().is_none());
    assert_eq!(
        store.get(&work.id).await.unwrap().unwrap().state,
        WorkState::NeedsAttention
    );
    assert!(!paths.trusted_state.exists());

    let other = store
        .create_from_first_message("symlink", "another.test")
        .await
        .unwrap();
    let other_paths = store.paths(&other.id).await.unwrap().unwrap();
    symlink(outside.path(), &other_paths.workspace).unwrap();
    assert!(matches!(
        store.provision(&other.id).await,
        Err(WorkStoreError::UnsafePath(_))
    ));
    assert_eq!(
        store.get(&other.id).await.unwrap().unwrap().state,
        WorkState::NeedsAttention
    );
    assert!(outside.path().is_dir());
}

#[tokio::test]
async fn tampered_directory_or_marker_quarantines_ready_work() {
    let home = tempfile::tempdir().unwrap();
    let store = WorkStore::open(home.path()).await.unwrap();
    let work = store
        .create_from_first_message("tamper", "example.test")
        .await
        .unwrap();
    store.provision(&work.id).await.unwrap();
    let paths = store.paths(&work.id).await.unwrap().unwrap();
    fs::set_permissions(&paths.workspace, fs::Permissions::from_mode(0o777)).unwrap();
    assert!(matches!(
        store.provision(&work.id).await,
        Err(WorkStoreError::UnsafePath(_))
    ));
    assert_eq!(
        store.get(&work.id).await.unwrap().unwrap().state,
        WorkState::NeedsAttention
    );

    let marker_work = store
        .create_from_first_message("marker-tamper", "another.example")
        .await
        .unwrap();
    store.provision(&marker_work.id).await.unwrap();
    let marker_path = store
        .paths(&marker_work.id)
        .await
        .unwrap()
        .unwrap()
        .workspace
        .join(".decepticon-work.json");
    fs::set_permissions(&marker_path, fs::Permissions::from_mode(0o666)).unwrap();
    assert!(matches!(
        store.provision(&marker_work.id).await,
        Err(WorkStoreError::UnsafePath(_))
    ));
    assert_eq!(
        store.get(&marker_work.id).await.unwrap().unwrap().state,
        WorkState::NeedsAttention
    );
}
