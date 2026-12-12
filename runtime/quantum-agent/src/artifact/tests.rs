use serde_json::Value;
use uuid::Uuid;

use super::registry::create_with_id;
use super::*;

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
