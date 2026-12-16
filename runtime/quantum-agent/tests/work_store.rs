use decepticon_quantum_runtime::work_store::{WorkId, WorkState, WorkStore, WorkStoreError};
#[cfg(unix)]
use std::fs;

#[tokio::test]
async fn first_message_is_atomic_and_idempotent_across_reopen() {
    let home = tempfile::tempdir().unwrap();
    let store = WorkStore::open(home.path()).await.unwrap();
    let first = store
        .create_from_first_message("desktop-1", "  Test  example.com  ")
        .await
        .unwrap();
    assert_eq!(first.state, WorkState::Provisioning);
    assert_eq!(first.title, "Test example.com");
    assert_eq!(store.list().await.unwrap(), vec![first.clone()]);
    let message = store.first_message(&first.id).await.unwrap().unwrap();
    assert_eq!(message.content, "  Test  example.com  ");

    drop(store);
    let reopened = WorkStore::open(home.path()).await.unwrap();
    let retry = reopened
        .create_from_first_message("desktop-1", "  Test  example.com  ")
        .await
        .unwrap();
    assert_eq!(retry, first);
    assert_eq!(reopened.list().await.unwrap().len(), 1);
    assert_eq!(
        reopened.first_message(&first.id).await.unwrap(),
        Some(message)
    );
}

#[tokio::test]
async fn request_id_cannot_be_reused_with_different_message() {
    let home = tempfile::tempdir().unwrap();
    let store = WorkStore::open(home.path()).await.unwrap();
    store
        .create_from_first_message("desktop-1", "alpha")
        .await
        .unwrap();
    let error = store
        .create_from_first_message("desktop-1", "beta")
        .await
        .unwrap_err();
    assert!(matches!(error, WorkStoreError::RequestConflict));
    assert_eq!(store.list().await.unwrap().len(), 1);
}

#[tokio::test]
async fn concurrent_clients_create_one_work_for_one_request() {
    let home = tempfile::tempdir().unwrap();
    let desktop = WorkStore::open(home.path()).await.unwrap();
    let terminal = WorkStore::open(home.path()).await.unwrap();
    let (left, right) = tokio::join!(
        desktop.create_from_first_message("shared-request", "example.com"),
        terminal.create_from_first_message("shared-request", "example.com"),
    );
    assert_eq!(left.unwrap(), right.unwrap());
    assert_eq!(desktop.list().await.unwrap().len(), 1);
}

#[tokio::test]
async fn rename_changes_only_the_display_label() {
    let home = tempfile::tempdir().unwrap();
    let store = WorkStore::open(home.path()).await.unwrap();
    let work = store
        .create_from_first_message("one", "example.com")
        .await
        .unwrap();
    let paths = store.paths(&work.id).await.unwrap();
    let renamed = store
        .rename(&work.id, "  Acme review  ")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(renamed.id, work.id);
    assert_eq!(renamed.title, "Acme review");
    assert_eq!(renamed.state, WorkState::Provisioning);
    assert_eq!(store.paths(&work.id).await.unwrap(), paths);
    assert_eq!(
        store
            .first_message(&work.id)
            .await
            .unwrap()
            .unwrap()
            .content,
        "example.com"
    );
    assert!(matches!(
        store.rename(&work.id, "\n").await,
        Err(WorkStoreError::InvalidInput(_))
    ));
    let unknown: WorkId = "work-00000000-0000-0000-0000-000000000000".parse().unwrap();
    assert!(store.rename(&unknown, "Unknown").await.unwrap().is_none());
}

#[tokio::test]
async fn host_state_is_separate_from_mountable_workspace() {
    let home = tempfile::tempdir().unwrap();
    let store = WorkStore::open(home.path()).await.unwrap();
    let work = store
        .create_from_first_message("one", "example.com")
        .await
        .unwrap();
    let paths = store.paths(&work.id).await.unwrap().unwrap();
    assert_eq!(
        paths.workspace,
        home.path().join("workspace").join(work.id.as_str())
    );
    assert_eq!(
        paths.trusted_state,
        home.path().join("state/engagements").join(work.id.as_str())
    );
    assert!(!paths.trusted_state.starts_with(&paths.workspace));
    assert!(!paths.workspace.starts_with(&paths.trusted_state));
    assert!(!paths.trusted_state.exists());
    assert!(!paths.workspace.exists());
    assert!(home.path().join("state/engagements/index.sqlite").exists());
    let unknown: WorkId = "work-00000000-0000-0000-0000-000000000000".parse().unwrap();
    assert!(store.paths(&unknown).await.unwrap().is_none());
}

#[tokio::test]
async fn invalid_input_writes_no_work() {
    let home = tempfile::tempdir().unwrap();
    let store = WorkStore::open(home.path()).await.unwrap();
    for (request, message) in [("", "hello"), ("line\nbreak", "hello"), ("good", " \n ")] {
        assert!(matches!(
            store.create_from_first_message(request, message).await,
            Err(WorkStoreError::InvalidInput(_))
        ));
    }
    assert!(store.list().await.unwrap().is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn rejects_symlinked_trusted_state_root() {
    use std::os::unix::fs::symlink;
    let home = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    symlink(outside.path(), home.path().join("state")).unwrap();
    assert!(matches!(
        WorkStore::open(home.path()).await,
        Err(WorkStoreError::UnsafePath(_))
    ));
}

#[cfg(unix)]
#[tokio::test]
async fn rejects_symlinked_index_file() {
    use std::os::unix::fs::symlink;
    let home = tempfile::tempdir().unwrap();
    let outside = tempfile::NamedTempFile::new().unwrap();
    fs::create_dir_all(home.path().join("state/engagements")).unwrap();
    symlink(
        outside.path(),
        home.path().join("state/engagements/index.sqlite"),
    )
    .unwrap();
    assert!(matches!(
        WorkStore::open(home.path()).await,
        Err(WorkStoreError::UnsafePath(_))
    ));
}
