use std::sync::Arc;

use quantum_agent_harness::backends::BackendCx;
use quantum_agent_harness::prelude::{BackendRef, FilesystemBackend, StateBackend};
use serde_json::{Value, json};
use uuid::Uuid;

use super::registry::create_with_id;
use super::*;
use crate::engagement_backend::EngagementBackend;

fn cases() -> Value {
    serde_json::from_str(include_str!("../../fixtures/artifact_registry_cases.json"))
        .expect("recorded Python artifact cases")
}

fn field<T: serde::de::DeserializeOwned>(cases: &Value, key: &str) -> T {
    serde_json::from_value(cases[key].clone()).expect("fixture field")
}

fn id(cases: &Value, key: &str) -> Uuid {
    Uuid::parse_str(cases[key].as_str().expect("fixture UUID")).expect("valid UUID")
}

#[test]
fn python_canonical_bytes_and_created_checkpoint_match() {
    let cases = cases();
    let draft: ArtifactDraft = field(&cases, "draft");
    let original: ArtifactRegistry = field(&cases, "initial_registry");
    assert_eq!(
        String::from_utf8(canonical_content(&draft).unwrap()).unwrap(),
        cases["canonical_utf8"]
    );
    assert_eq!(
        sha256_hex(&canonical_content(&draft).unwrap()),
        cases["canonical_sha256"]
    );
    let created =
        create_with_id(&original, draft, "create-one", id(&cases, "finding_uuid")).unwrap();
    assert_eq!(
        serde_json::to_value(&created).unwrap(),
        cases["created_registry"]
    );
    assert_eq!(
        create_with_id(
            &created,
            field(&cases, "draft"),
            "create-one",
            Uuid::new_v4()
        )
        .unwrap(),
        created
    );
}

#[test]
fn python_commit_markdown_hash_and_rename_history_match() {
    let cases = cases();
    let created: ArtifactRegistry = field(&cases, "created_registry");
    let actor: ActorContext = field(&cases, "actor");
    let request: CommitRequest = field(&cases, "commit_request");
    let committed = commit(&created, &request, &actor).unwrap();
    assert_eq!(
        serde_json::to_value(&committed).unwrap(),
        cases["committed_registry"]
    );
    let renamed = update_draft(&committed, field(&cases, "renamed_draft_update"), &actor).unwrap();
    assert_eq!(
        serde_json::to_value(&renamed).unwrap(),
        cases["renamed_registry"]
    );
    let renamed = commit(&renamed, &field(&cases, "rename_commit_request"), &actor).unwrap();
    assert_eq!(
        serde_json::to_value(&renamed).unwrap(),
        cases["renamed_committed_registry"]
    );
    let finding = get_artifact(&renamed, id(&cases, "finding_uuid")).unwrap();
    assert_eq!(finding.revision(), 2);
    assert_eq!(finding.aliases, ["findings/high_01_tenant-read.md"]);
}

#[test]
fn python_reporter_verdict_and_pinned_link_match() {
    let cases = cases();
    let committed: ArtifactRegistry = field(&cases, "committed_registry");
    let reporter: ActorContext = field(&cases, "reporter_actor");
    let changed = update_draft(&committed, field(&cases, "draft_update"), &reporter).unwrap();
    assert_eq!(
        serde_json::to_value(&changed).unwrap(),
        cases["changed_registry"]
    );
    let draft: ArtifactDraft = field(&cases, "hypothesis_draft");
    let linked = create_with_id(
        &changed,
        draft,
        "create-linked",
        id(&cases, "hypothesis_uuid"),
    )
    .unwrap();
    assert_eq!(
        serde_json::to_value(&linked).unwrap(),
        cases["linked_registry"]
    );
}

#[test]
fn stale_versions_key_reuse_and_bad_links_fail_closed() {
    let cases = cases();
    let committed: ArtifactRegistry = field(&cases, "committed_registry");
    let actor: ActorContext = field(&cases, "actor");
    let mut request: CommitRequest = field(&cases, "commit_request");
    assert_eq!(commit(&committed, &request, &actor).unwrap(), committed);
    request.operation_key = "stale".into();
    assert_eq!(
        commit(&committed, &request, &actor).unwrap_err().0,
        "Stale committed revision"
    );
    let mut update: DraftUpdate = field(&cases, "draft_update");
    update.expected_draft_version = 2;
    assert_eq!(
        update_draft(&committed, update, &actor).unwrap_err().0,
        "Stale draft version"
    );
    let mut changed: ArtifactDraft = field(&cases, "draft");
    changed.body = "different".into();
    assert!(
        create(&committed, changed, "create-one")
            .unwrap_err()
            .0
            .contains("different input")
    );
    let mut hypothesis: ArtifactDraft = field(&cases, "hypothesis_draft");
    hypothesis.links[0].content_hash = Some("0".repeat(64));
    assert!(
        create(&committed, hypothesis, "bad-link")
            .unwrap_err()
            .0
            .contains("Pinned reference")
    );
}

#[test]
fn only_one_report_and_slug_confinement() {
    let cases = cases();
    let mut registry: ArtifactRegistry = field(&cases, "initial_registry");
    let report = ArtifactDraft {
        kind: ArtifactKind::AssessmentReport,
        title: "Summary".into(),
        slug: "summary".into(),
        body: "Report".into(),
        severity: None,
        metadata: Default::default(),
        links: vec![],
    };
    registry = create_with_id(
        &registry,
        report.clone(),
        "report-one",
        id(&cases, "finding_uuid"),
    )
    .unwrap();
    assert_eq!(
        create(&registry, report, "report-two").unwrap_err().0,
        "Only one assessment report is allowed"
    );
    for slug in ["../escape", "bad/name", "UPPER-case", "bad--slug", "a"] {
        let mut draft: ArtifactDraft = field(&cases, "draft");
        draft.slug = slug.into();
        assert!(draft.validate().is_err());
    }
}

#[test]
fn checkpoint_schema_and_info_log_contract() {
    let cases = cases();
    let mut registry: ArtifactRegistry = field(&cases, "committed_registry");
    registry.schema_version = 3;
    assert!(registry.validate().is_err());
    registry.schema_version = 2;
    let mut draft: ArtifactDraft = field(&cases, "draft");
    draft.links = vec![ArtifactLink {
        relation: ArtifactRelation::Reports,
        document_uuid: registry.information_log_uuid,
        revision: None,
        content_hash: None,
    }];
    assert!(
        create(&registry, draft, "no-info-log")
            .unwrap_err()
            .0
            .contains("Information log has no committed projection")
    );
    assert!(render_info_log(&registry).starts_with(&format!(
        "---\nschema_version: 2\ndocument_type: information_log\ndocument_uuid: {}\nrevision: 0\n---\n\n",
        registry.information_log_uuid
    )));
}

#[test]
fn nested_checkpoint_constraints_reject_invalid_history() {
    let cases = cases();
    let mut registry = cases["committed_registry"].clone();
    let artifact_key = registry["artifacts"]
        .as_object()
        .unwrap()
        .keys()
        .next()
        .unwrap()
        .clone();
    let original = registry.clone();
    registry["artifacts"][&artifact_key]["revisions"][0]["schema_version"] = 3.into();
    assert!(serde_json::from_value::<ArtifactRegistry>(registry.clone()).is_err());
    registry = original.clone();
    registry["artifacts"][&artifact_key]["revisions"][0]["revision"] = 0.into();
    assert!(serde_json::from_value::<ArtifactRegistry>(registry).is_err());

    let mut projection = serde_json::json!({
        "document_uuid": cases["finding_uuid"],
        "revision": 1,
        "markdown": "",
        "markdown_sha256": "",
        "entries": []
    });
    assert!(serde_json::from_value::<InformationLogProjection>(projection.clone()).is_ok());
    projection["document_type"] = "other".into();
    assert!(serde_json::from_value::<InformationLogProjection>(projection.clone()).is_err());
    projection["document_type"] = "information_log".into();
    projection["revision"] = 0.into();
    assert!(serde_json::from_value::<InformationLogProjection>(projection.clone()).is_err());
    projection["revision"] = 1.into();
    projection["schema_version"] = 3.into();
    let mut history = original;
    history["information_log_history"] = serde_json::json!([projection]);
    assert!(serde_json::from_value::<ArtifactRegistry>(history).is_err());
}

#[test]
fn checkpoint_decode_rejects_invalid_drafts_links_and_actors() {
    let cases = cases();
    let valid_link = cases["hypothesis_draft"]["links"][0].clone();
    assert!(serde_json::from_value::<ArtifactLink>(valid_link.clone()).is_ok());
    assert!(serde_json::from_value::<ArtifactDraft>(cases["draft"].clone()).is_ok());
    assert!(serde_json::from_value::<ActorContext>(cases["actor"].clone()).is_ok());

    let mut link = valid_link.clone();
    link.as_object_mut().unwrap().remove("content_hash");
    assert!(serde_json::from_value::<ArtifactLink>(link).is_err());
    let mut link = valid_link;
    link["content_hash"] = "not-a-sha256".into();
    assert!(serde_json::from_value::<ArtifactLink>(link).is_err());

    let mut draft = cases["draft"].clone();
    draft["severity"] = Value::Null;
    assert!(serde_json::from_value::<ArtifactDraft>(draft).is_err());
    let mut draft = cases["draft"].clone();
    draft["title"] = "".into();
    assert!(serde_json::from_value::<ArtifactDraft>(draft).is_err());

    let mut actor = cases["actor"].clone();
    actor["actor"] = "".into();
    assert!(serde_json::from_value::<ActorContext>(actor).is_err());

    let mut registry = cases["linked_registry"].clone();
    let hypothesis_key = cases["hypothesis_uuid"].as_str().unwrap();
    registry["artifacts"][hypothesis_key]["draft"]["links"][0]
        .as_object_mut()
        .unwrap()
        .remove("content_hash");
    assert!(serde_json::from_value::<ArtifactRegistry>(registry).is_err());
}

#[test]
fn python_float_metadata_bytes_match_canonical_and_markdown() {
    let cases = cases();
    let numeric: Value =
        serde_json::from_str(include_str!("../../fixtures/artifact_numeric_cases.json"))
            .expect("Python numeric artifact fixture");
    let mut draft: ArtifactDraft = field(&cases, "draft");
    draft.metadata = serde_json::from_str(numeric["metadata_raw"].as_str().unwrap()).unwrap();
    let canonical = String::from_utf8(canonical_content(&draft).unwrap()).unwrap();
    assert_eq!(canonical, numeric["canonical_utf8"]);
    assert_eq!(
        sha256_hex(canonical.as_bytes()),
        numeric["canonical_sha256"]
    );
    let registry: ArtifactRegistry = field(&cases, "committed_registry");
    let mut artifact = registry.artifacts.values().next().unwrap().clone();
    artifact.draft = draft;
    let markdown = render_artifact(&artifact, 1, &"a".repeat(64)).unwrap();
    assert_eq!(markdown, numeric["markdown"]);
    assert_eq!(sha256_hex(markdown.as_bytes()), numeric["markdown_sha256"]);
}

#[test]
fn stored_markdown_integrity_is_checked_before_use() {
    let cases = cases();
    let original: ArtifactRegistry = field(&cases, "renamed_committed_registry");
    original.validate().expect("valid historical checkpoint");

    let artifact_id = id(&cases, "finding_uuid").to_string();
    let mut modified = original.clone();
    let artifact = modified.artifacts.get_mut(&artifact_id).unwrap();
    artifact.revisions[0]
        .markdown
        .push_str("\nUnexpected text.");
    assert!(
        modified.validate().is_err(),
        "modified historical revision must fail validation"
    );

    let mut modified = original.clone();
    let artifact = modified.artifacts.get_mut(&artifact_id).unwrap();
    artifact.revisions.last_mut().unwrap().markdown_sha256 = "0".repeat(64);
    assert!(
        modified.validate().is_err(),
        "wrong digest for unchanged Markdown must fail validation"
    );
}

fn workspace_state() -> Value {
    json!({"workspace_path": "/workspace/run-a"})
}

fn filesystem_backend(root: &std::path::Path) -> BackendRef {
    Arc::new(EngagementBackend::new(
        Arc::new(FilesystemBackend::new(root, true)),
        false,
    ))
}

fn state_backend() -> BackendRef {
    Arc::new(EngagementBackend::new(Arc::new(StateBackend), false))
}

fn run_file(root: &std::path::Path, relative: &str) -> std::path::PathBuf {
    root.join("workspace").join("run-a").join(relative)
}

fn committed_finding() -> ArtifactRegistry {
    let cases = cases();
    field(&cases, "committed_registry")
}

fn finding_uuid() -> Uuid {
    id(&cases(), "finding_uuid")
}

#[tokio::test]
async fn create_only_materialize_writes_the_registry_envelope() {
    let root = tempfile::tempdir().unwrap();
    let backend = filesystem_backend(root.path());
    let created: ArtifactRegistry = field(&cases(), "created_registry");
    let mut cx = BackendCx::new(&workspace_state(), None, None);
    let published = materialize(&created, &backend, &mut cx).await.unwrap();
    assert!(published.materialized);
    let registry_path = run_file(root.path(), "plan/artifact-registry.json");
    let bytes = std::fs::read(&registry_path).unwrap();
    assert_eq!(bytes, dump_indent2(&published).unwrap());
    assert!(!bytes.ends_with(b"\n"));
    assert!(!run_file(root.path(), "findings/high_01_tenant-read.md").exists());
    assert!(
        !run_file(
            root.path(),
            &format!("plan/artifacts/{}/000001.json", finding_uuid())
        )
        .exists()
    );
}

#[tokio::test]
async fn commit_materialize_writes_snapshot_view_and_registry() {
    let root = tempfile::tempdir().unwrap();
    let backend = filesystem_backend(root.path());
    let committed = committed_finding();
    let mut cx = BackendCx::new(&workspace_state(), None, None);
    let published = materialize(&committed, &backend, &mut cx).await.unwrap();
    let artifact = get_artifact(&published, finding_uuid()).unwrap();
    let snapshot = std::fs::read(run_file(
        root.path(),
        &format!("plan/artifacts/{}/000001.json", finding_uuid()),
    ))
    .unwrap();
    assert_eq!(snapshot, dump_indent2(&artifact.revisions[0]).unwrap());
    assert_eq!(
        snapshot,
        include_bytes!("../../fixtures/python_committed_revision.json")
    );
    assert!(!snapshot.ends_with(b"\n"));
    assert_eq!(
        std::fs::read_to_string(run_file(root.path(), &artifact.revisions[0].relative_path))
            .unwrap(),
        artifact.revisions[0].markdown
    );
    let registry = std::fs::read(run_file(root.path(), "plan/artifact-registry.json")).unwrap();
    assert_eq!(registry, dump_indent2(&published).unwrap());
    assert_eq!(
        registry,
        include_bytes!("../../fixtures/python_committed_registry.json")
    );
    assert!(!registry.ends_with(b"\n"));
}

#[tokio::test]
async fn partial_snapshot_retry_recovers_after_interrupted_write() {
    let root = tempfile::tempdir().unwrap();
    let snapshot = run_file(
        root.path(),
        &format!("plan/artifacts/{}/000001.json", finding_uuid()),
    );
    std::fs::create_dir_all(snapshot.parent().unwrap()).unwrap();
    std::fs::write(&snapshot, b"{\n  \"sc").unwrap();
    let backend = filesystem_backend(root.path());
    let mut cx = BackendCx::new(&workspace_state(), None, None);
    let published = materialize(&committed_finding(), &backend, &mut cx)
        .await
        .unwrap();
    assert!(published.materialized);
    assert_eq!(
        std::fs::read(&snapshot).unwrap(),
        dump_indent2(&get_artifact(&published, finding_uuid()).unwrap().revisions[0]).unwrap()
    );
}

#[tokio::test]
async fn empty_registry_retry_recovers_after_interrupted_write() {
    let root = tempfile::tempdir().unwrap();
    let path = run_file(root.path(), REGISTRY_PATH);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, b"").unwrap();
    let backend = filesystem_backend(root.path());
    let mut cx = BackendCx::new(&workspace_state(), None, None);
    let published = materialize(&committed_finding(), &backend, &mut cx)
        .await
        .unwrap();
    assert!(published.materialized);
    assert!(!std::fs::read(&path).unwrap().is_empty());
}

fn committed_named(slug: &str, key: &str) -> ArtifactRegistry {
    let cases = cases();
    let mut draft: ArtifactDraft = field(&cases, "draft");
    draft.slug = slug.into();
    draft.title = slug.into();
    let created = create(
        &ArtifactRegistry::default(),
        draft,
        &format!("create-{key}"),
    )
    .unwrap();
    let artifact = list_artifacts(&created, None)[0];
    commit(
        &created,
        &CommitRequest {
            document_uuid: artifact.document_uuid,
            expected_revision: artifact.revision(),
            operation_key: format!("commit-{key}"),
            reason: "handoff".into(),
        },
        &field(&cases, "actor"),
    )
    .unwrap()
}

#[tokio::test]
async fn empty_registry_cannot_hide_a_prior_committed_document() {
    let root = tempfile::tempdir().unwrap();
    let backend = filesystem_backend(root.path());
    let first = committed_named("thread-a-finding", "a");
    let second = committed_named("thread-b-finding", "b");
    let mut cx = BackendCx::new(&workspace_state(), None, None);
    materialize(&first, &backend, &mut cx).await.unwrap();
    let path = run_file(root.path(), REGISTRY_PATH);
    std::fs::write(&path, b"").unwrap();
    let error = materialize(&second, &backend, &mut cx).await.unwrap_err();
    assert!(error.detail.contains("registry"));
    let restored = materialize(&first, &backend, &mut cx).await.unwrap();
    assert_eq!(
        restored.artifacts.keys().cloned().collect::<Vec<_>>(),
        first.artifacts.keys().cloned().collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn missing_registry_cannot_hide_a_prior_committed_document() {
    let root = tempfile::tempdir().unwrap();
    let backend = filesystem_backend(root.path());
    let first = committed_named("thread-a-finding", "a");
    let second = committed_named("thread-b-finding", "b");
    let mut cx = BackendCx::new(&workspace_state(), None, None);
    materialize(&first, &backend, &mut cx).await.unwrap();
    std::fs::remove_file(run_file(root.path(), REGISTRY_PATH)).unwrap();
    assert!(materialize(&second, &backend, &mut cx).await.is_err());
    materialize(&first, &backend, &mut cx).await.unwrap();
}

#[tokio::test]
async fn matching_snapshot_retry_succeeds_and_changed_bytes_fail_closed() {
    let root = tempfile::tempdir().unwrap();
    let backend = filesystem_backend(root.path());
    let committed = committed_finding();
    let mut cx = BackendCx::new(&workspace_state(), None, None);
    materialize(&committed, &backend, &mut cx).await.unwrap();
    let mut retry = BackendCx::new(&workspace_state(), None, None);
    materialize(&committed, &backend, &mut retry).await.unwrap();
    let snapshot_path = run_file(
        root.path(),
        &format!("plan/artifacts/{}/000001.json", finding_uuid()),
    );
    std::fs::write(&snapshot_path, b"corrupted").unwrap();
    let mut failed = BackendCx::new(&workspace_state(), None, None);
    let error = materialize(&committed, &backend, &mut failed)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("Immutable snapshot differs"));
    assert_eq!(std::fs::read(&snapshot_path).unwrap(), b"corrupted");
}

#[tokio::test]
async fn transfer_errors_are_not_treated_as_missing_files() {
    let root = tempfile::tempdir().unwrap();
    let snapshot = run_file(
        root.path(),
        &format!("plan/artifacts/{}/000001.json", finding_uuid()),
    );
    std::fs::create_dir_all(&snapshot).unwrap();
    let backend = filesystem_backend(root.path());
    let committed = committed_finding();
    let mut cx = BackendCx::new(&workspace_state(), None, None);
    let error = materialize(&committed, &backend, &mut cx)
        .await
        .unwrap_err();
    assert_ne!(error.detail, "file_not_found");
    assert_eq!(error.detail, "workspace backend file transfer failed");
    assert!(snapshot.is_dir());
    assert!(
        !run_file(root.path(), "plan/artifact-registry.json").exists(),
        "a transfer error must not publish the registry envelope"
    );
}

#[tokio::test]
async fn state_backend_publication_returns_checkpoint_files() {
    let backend = state_backend();
    let committed = committed_finding();
    let mut cx = BackendCx::new(&workspace_state(), None, None);
    let published = materialize(&committed, &backend, &mut cx).await.unwrap();
    let files = pending_files(&cx).expect("state backend files");
    let registry = files["/workspace/run-a/plan/artifact-registry.json"]["content"]
        .as_str()
        .unwrap();
    assert_eq!(registry.as_bytes(), dump_indent2(&published).unwrap());
    assert!(!registry.ends_with('\n'));
    let snapshot = files[format!(
        "/workspace/run-a/plan/artifacts/{}/000001.json",
        finding_uuid()
    )]["content"]
        .as_str()
        .unwrap();
    assert!(snapshot.starts_with("{\n  \"schema_version\": 2"));
    assert!(!snapshot.ends_with('\n'));
}

#[tokio::test]
async fn renamed_commit_publishes_an_alias_redirect() {
    let root = tempfile::tempdir().unwrap();
    let backend = filesystem_backend(root.path());
    let renamed: ArtifactRegistry = field(&cases(), "renamed_committed_registry");
    let mut cx = BackendCx::new(&workspace_state(), None, None);
    let published = materialize(&renamed, &backend, &mut cx).await.unwrap();
    let artifact = get_artifact(&published, finding_uuid()).unwrap();
    assert_eq!(
        std::fs::read_to_string(run_file(root.path(), "findings/high_01_tenant-read.md")).unwrap(),
        "Moved to [FIND-01](medium_01_tenant-read-renamed.md).\n"
    );
    assert_eq!(
        std::fs::read_to_string(run_file(
            root.path(),
            &artifact.revisions.last().unwrap().relative_path
        ))
        .unwrap(),
        artifact.revisions.last().unwrap().markdown
    );
}

fn info_draft(title: &str, slug: &str, body: &str) -> ArtifactDraft {
    ArtifactDraft {
        kind: ArtifactKind::InfoEntry,
        title: title.into(),
        slug: slug.into(),
        body: body.into(),
        severity: None,
        metadata: Default::default(),
        links: vec![],
    }
}

fn commit_latest(registry: ArtifactRegistry, key: &str) -> ArtifactRegistry {
    let artifact = registry.artifacts.values().last().unwrap();
    commit(
        &registry,
        &CommitRequest {
            document_uuid: artifact.document_uuid,
            expected_revision: artifact.revision(),
            operation_key: key.into(),
            reason: "result".into(),
        },
        &ActorContext {
            actor: "decepticon".into(),
            role: "decepticon".into(),
            objective_id: None,
        },
    )
    .unwrap()
}

#[tokio::test]
async fn info_entries_publish_one_log_and_history() {
    let root = tempfile::tempdir().unwrap();
    let backend = filesystem_backend(root.path());
    let actor = ActorContext {
        actor: "decepticon".into(),
        role: "decepticon".into(),
        objective_id: None,
    };
    let first = commit_latest(
        create(
            &ArtifactRegistry {
                information_log_uuid: Uuid::parse_str("00000000-0000-4000-8000-000000000099")
                    .unwrap(),
                ..ArtifactRegistry::default()
            },
            info_draft("Control", "control-result", "First observation"),
            "info-1",
        )
        .unwrap(),
        "info-commit-1",
    );
    let mut cx = BackendCx::new(&workspace_state(), None, None);
    let published = materialize(&first, &backend, &mut cx).await.unwrap();
    let first_log = published.information_log.clone().unwrap();
    assert_eq!(
        std::fs::read_to_string(run_file(root.path(), INFO_PATH)).unwrap(),
        first_log.markdown
    );
    assert!(
        !run_file(root.path(), "findings")
            .read_dir()
            .unwrap()
            .any(|entry| entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with("info_01_"))
    );
    let edited = update_draft(
        &published,
        DraftUpdate {
            document_uuid: published.artifacts.values().next().unwrap().document_uuid,
            expected_draft_version: 1,
            draft: info_draft("Control", "control-result", "Second observation"),
        },
        &actor,
    )
    .unwrap();
    let second = commit_latest(edited, "info-commit-2");
    let mut again = BackendCx::new(&workspace_state(), None, None);
    let republished = materialize(&second, &backend, &mut again).await.unwrap();
    assert!(
        republished
            .information_log_history
            .iter()
            .any(|entry| entry.revision == first_log.revision)
    );
    assert!(
        republished
            .information_log_history
            .iter()
            .any(|entry| entry.revision == republished.information_log.as_ref().unwrap().revision)
    );
    let snapshot = std::fs::read(run_file(
        root.path(),
        &format!(
            "plan/artifacts/{}/{:06}.json",
            republished.information_log_uuid,
            republished.information_log.as_ref().unwrap().revision
        ),
    ))
    .unwrap();
    assert_eq!(
        snapshot,
        dump_indent2(republished.information_log.as_ref().unwrap()).unwrap()
    );
}

#[tokio::test]
async fn missing_workspace_path_does_not_publish_outside_the_run() {
    let root = tempfile::tempdir().unwrap();
    let backend = filesystem_backend(root.path());
    let created: ArtifactRegistry = field(&cases(), "created_registry");
    let mut cx = BackendCx::new(&json!({}), None, None);
    let error = materialize(&created, &backend, &mut cx).await.unwrap_err();
    assert_ne!(error.detail, "file_not_found");
    assert!(!error.detail.is_empty());
    assert!(!run_file(root.path(), "plan/artifact-registry.json").exists());
    assert!(!root.path().join("plan/artifact-registry.json").exists());
    assert!(
        !root
            .path()
            .join("workspace/plan/artifact-registry.json")
            .exists()
    );
}

#[tokio::test]
async fn uncommitted_draft_edit_does_not_change_the_published_view() {
    let root = tempfile::tempdir().unwrap();
    let backend = filesystem_backend(root.path());
    let committed = committed_finding();
    let mut cx = BackendCx::new(&workspace_state(), None, None);
    materialize(&committed, &backend, &mut cx).await.unwrap();
    let artifact = get_artifact(&committed, finding_uuid()).unwrap();
    let committed_markdown = artifact.revisions.last().unwrap().markdown.clone();
    let mut draft = artifact.draft.clone();
    draft.body.push_str("\nDraft only.");
    let edited = update_draft(
        &committed,
        DraftUpdate {
            document_uuid: finding_uuid(),
            expected_draft_version: artifact.draft_version,
            draft,
        },
        &ActorContext {
            actor: "decepticon".into(),
            role: "decepticon".into(),
            objective_id: None,
        },
    )
    .unwrap();
    let mut again = BackendCx::new(&workspace_state(), None, None);
    materialize(&edited, &backend, &mut again).await.unwrap();
    assert_eq!(
        std::fs::read_to_string(run_file(root.path(), "findings/high_01_tenant-read.md")).unwrap(),
        committed_markdown
    );
}

#[tokio::test]
async fn stale_registry_is_rejected_before_any_writes() {
    let root = tempfile::tempdir().unwrap();
    let backend = filesystem_backend(root.path());
    let mut cx = BackendCx::new(&workspace_state(), None, None);
    let published = materialize(&committed_finding(), &backend, &mut cx)
        .await
        .unwrap();
    let path = run_file(root.path(), REGISTRY_PATH);
    let before = std::fs::read(&path).unwrap();
    let mut stale = published.clone();
    stale.artifacts.clear();
    let error = materialize(&stale, &backend, &mut cx).await.unwrap_err();
    assert!(error.detail.contains("registry conflict"));
    assert_eq!(std::fs::read(&path).unwrap(), before);
    materialize(&published, &backend, &mut cx).await.unwrap();
    std::fs::write(&path, b"{").unwrap();
    assert!(materialize(&published, &backend, &mut cx).await.is_err());
    assert_eq!(std::fs::read(path).unwrap(), b"{");
}

fn listed_ids(root: &std::path::Path) -> Vec<String> {
    let registry: ArtifactRegistry =
        serde_json::from_slice(&std::fs::read(run_file(root, REGISTRY_PATH)).unwrap()).unwrap();
    let mut ids: Vec<_> = registry.artifacts.keys().cloned().collect();
    ids.sort();
    ids
}

#[tokio::test]
async fn second_thread_document_stays_listed_in_shared_workspace() {
    let root = tempfile::tempdir().unwrap();
    let backend = filesystem_backend(root.path());
    let first = committed_named("thread-a-finding", "a");
    let second = committed_named("thread-b-finding", "b");
    let mut cx = BackendCx::new(&workspace_state(), None, None);
    materialize(&first, &backend, &mut cx).await.unwrap();
    materialize(&second, &backend, &mut cx).await.unwrap();
    let mut expected: Vec<_> = first
        .artifacts
        .keys()
        .chain(second.artifacts.keys())
        .cloned()
        .collect();
    expected.sort();
    assert_eq!(listed_ids(root.path()), expected);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_first_save_lists_both_thread_documents() {
    let root = tempfile::tempdir().unwrap();
    let first = committed_named("thread-a-finding", "a");
    let second = committed_named("thread-b-finding", "b");
    let mut expected: Vec<_> = first
        .artifacts
        .keys()
        .chain(second.artifacts.keys())
        .cloned()
        .collect();
    expected.sort();
    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let left_root = root.path().to_path_buf();
    let right_root = root.path().to_path_buf();
    let left_barrier = barrier.clone();
    let right_barrier = barrier.clone();
    let left = tokio::spawn(async move {
        let backend = filesystem_backend(&left_root);
        let mut cx = BackendCx::new(&workspace_state(), None, None);
        left_barrier.wait().await;
        materialize(&first, &backend, &mut cx).await
    });
    let right = tokio::spawn(async move {
        let backend = filesystem_backend(&right_root);
        let mut cx = BackendCx::new(&workspace_state(), None, None);
        right_barrier.wait().await;
        materialize(&second, &backend, &mut cx).await
    });
    left.await.unwrap().unwrap();
    right.await.unwrap().unwrap();
    assert_eq!(listed_ids(root.path()), expected);
}

#[test]
fn host_lock_open_failure_fails_closed() {
    let root = tempfile::tempdir().unwrap();
    let lock = root.path().join("plan").join(".artifact-registry.lock");
    std::fs::create_dir_all(&lock).unwrap();
    let error = super::storage::acquire_host_lock(&lock).unwrap_err();
    assert!(error.detail.contains("Workspace lock unavailable"));
}

fn committed_named_body(slug: &str, key: &str, body: &str) -> ArtifactRegistry {
    let cases = cases();
    let mut draft: ArtifactDraft = field(&cases, "draft");
    draft.slug = slug.into();
    draft.title = slug.into();
    draft.body = body.into();
    let created = create(
        &ArtifactRegistry::default(),
        draft,
        &format!("create-{key}"),
    )
    .unwrap();
    let artifact = list_artifacts(&created, None)[0];
    commit(
        &created,
        &CommitRequest {
            document_uuid: artifact.document_uuid,
            expected_revision: artifact.revision(),
            operation_key: format!("commit-{key}"),
            reason: "handoff".into(),
        },
        &field(&cases, "actor"),
    )
    .unwrap()
}

fn assert_listed_views_match_revisions(root: &std::path::Path) {
    let registry: ArtifactRegistry =
        serde_json::from_slice(&std::fs::read(run_file(root, REGISTRY_PATH)).unwrap()).unwrap();
    for artifact in registry.artifacts.values() {
        let revision = artifact.revisions.last().unwrap();
        assert_eq!(
            std::fs::read_to_string(run_file(root, &revision.relative_path)).unwrap(),
            revision.markdown
        );
    }
}

#[tokio::test]
async fn shared_workspace_same_view_path_keeps_first_revision_readable() {
    let root = tempfile::tempdir().unwrap();
    let backend = filesystem_backend(root.path());
    let first = committed_named_body("shared-finding", "a", "# Body A unique");
    let second = committed_named_body("shared-finding", "b", "# Body B unique");
    let first_artifact = list_artifacts(&first, None)[0];
    let second_artifact = list_artifacts(&second, None)[0];
    assert_eq!(
        first_artifact.revisions.last().unwrap().relative_path,
        second_artifact.revisions.last().unwrap().relative_path
    );
    let mut cx = BackendCx::new(&workspace_state(), None, None);
    materialize(&first, &backend, &mut cx).await.unwrap();
    let error = materialize(&second, &backend, &mut cx).await.unwrap_err();
    assert!(error.detail.contains("conflict"));
    assert_listed_views_match_revisions(root.path());
    assert_eq!(
        listed_ids(root.path()),
        vec![first_artifact.document_uuid.to_string()]
    );
    assert!(
        !run_file(
            root.path(),
            &format!("plan/artifacts/{}", second_artifact.document_uuid)
        )
        .exists()
    );
    materialize(&first, &backend, &mut cx).await.unwrap();
    assert_listed_views_match_revisions(root.path());
}

#[tokio::test]
async fn shared_workspace_views_match_each_revision_after_reopen() {
    let root = tempfile::tempdir().unwrap();
    let backend = filesystem_backend(root.path());
    let first = committed_named_body("thread-a-finding", "a", "# Body A unique");
    let second = committed_named_body("thread-b-finding", "b", "# Body B unique");
    let mut expected: Vec<_> = first
        .artifacts
        .keys()
        .chain(second.artifacts.keys())
        .cloned()
        .collect();
    expected.sort();
    let mut cx = BackendCx::new(&workspace_state(), None, None);
    materialize(&first, &backend, &mut cx).await.unwrap();
    materialize(&second, &backend, &mut cx).await.unwrap();
    assert_eq!(listed_ids(root.path()), expected);
    assert_listed_views_match_revisions(root.path());
    materialize(&first, &backend, &mut cx).await.unwrap();
    materialize(&second, &backend, &mut cx).await.unwrap();
    assert_eq!(listed_ids(root.path()), expected);
    assert_listed_views_match_revisions(root.path());
}

#[tokio::test]
async fn registry_retry_requires_matching_preparation_and_prefix() {
    use sha2::{Digest, Sha256};
    let root = tempfile::tempdir().unwrap();
    let backend = filesystem_backend(root.path());
    let mut cx = BackendCx::new(&workspace_state(), None, None);
    let first = committed_finding();
    let path = run_file(root.path(), REGISTRY_PATH);
    let pending = run_file(root.path(), "plan/.artifact-registry.pending");
    let mut expected = first.clone();
    expected.materialized = true;
    let bytes = dump_indent2(&expected).unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&pending, format!("v1:{:x}", Sha256::digest(&bytes))).unwrap();
    std::fs::write(&path, &bytes[..55]).unwrap();
    assert!(
        materialize(&committed_named("other", "b"), &backend, &mut cx)
            .await
            .is_err()
    );
    assert_eq!(std::fs::read(&path).unwrap(), &bytes[..55]);
    std::fs::write(&path, b"wrong").unwrap();
    assert!(materialize(&first, &backend, &mut cx).await.is_err());
    std::fs::write(&path, &bytes[..55]).unwrap();
    materialize(&first, &backend, &mut cx).await.unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    std::fs::write(&pending, format!("v1:{:x}", Sha256::digest(&bytes))).unwrap();
    materialize(&first, &backend, &mut cx).await.unwrap();
    assert_eq!(std::fs::read(&pending).unwrap(), b"done");
    std::fs::write(&path, &bytes[..55]).unwrap();
    assert!(materialize(&first, &backend, &mut cx).await.is_err());
}

#[tokio::test]
async fn truncation_after_registry_commit_is_not_an_interrupted_first_write() {
    let root = tempfile::tempdir().unwrap();
    let backend = filesystem_backend(root.path());
    let mut cx = BackendCx::new(&workspace_state(), None, None);
    let first = committed_finding();
    materialize(&first, &backend, &mut cx).await.unwrap();
    let path = run_file(
        root.path(),
        &format!("plan/artifacts/{}/000001.json", finding_uuid()),
    );
    let bytes = std::fs::read(&path).unwrap();
    for n in [7, 0] {
        std::fs::write(&path, &bytes[..n]).unwrap();
        let error = materialize(&first, &backend, &mut cx).await.unwrap_err();
        assert!(error.detail.contains("Immutable snapshot differs"));
        assert_eq!(std::fs::read(&path).unwrap(), &bytes[..n]);
    }
}
