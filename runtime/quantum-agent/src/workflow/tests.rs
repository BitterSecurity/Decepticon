use super::*;

#[derive(Deserialize)]
struct ExpectedContract {
    sha256: String,
    length: usize,
}

#[derive(Deserialize)]
struct ExpectedCatalogEntry {
    directory: String,
    id: String,
    version: String,
    sha256: String,
    compiled: HashMap<String, ExpectedContract>,
}

#[test]
fn bundled_catalog_matches_python_recordings() {
    let cases: Vec<ExpectedCatalogEntry> =
        serde_json::from_str(include_str!("../../fixtures/workflow_catalog_cases.json")).unwrap();
    let catalog = WorkflowCatalog::bundled().unwrap();
    for case in cases {
        let snapshot = catalog.resolve(&case.id, Some(&case.version)).unwrap();
        assert_eq!(snapshot.sha256, case.sha256, "{}", case.directory);
        let document = snapshot.validate().unwrap();
        for (role, expected) in case.compiled {
            let compiled = document.compile(&role).unwrap();
            assert_eq!(compiled.len(), expected.length, "{} {role}", case.directory);
            assert_eq!(
                format!("{:x}", Sha256::digest(compiled.as_bytes())),
                expected.sha256,
                "{} {role}",
                case.directory
            );
        }
    }
    assert_eq!(catalog.resolve("red-team", None).unwrap().version, "2");
}

#[test]
fn rejects_tampered_snapshot_and_selection_conflicts() {
    let catalog = WorkflowCatalog::bundled().unwrap();
    let snapshot = catalog.resolve("red-team", None).unwrap().clone();
    let pin = serde_json::to_string(&snapshot).unwrap();
    let mut tampered = snapshot.clone();
    tampered.source.push_str("\nchanged");
    assert!(tampered.validate().is_err());
    let selection = WorkflowSelection {
        workflow_id: Some("pentest".into()),
        ..WorkflowSelection::default()
    };
    assert!(resolve_workflow(&catalog, &selection, Some(&pin), Purpose::Execution).is_err());
    let selection = WorkflowSelection {
        workflow_version: Some("2".into()),
        ..WorkflowSelection::default()
    };
    assert!(resolve_workflow(&catalog, &selection, None, Purpose::Execution).is_err());
    assert!(
        resolve_workflow(
            &catalog,
            &WorkflowSelection::default(),
            Some(&pin),
            Purpose::Planning
        )
        .is_err()
    );
    assert_eq!(
        resolve_workflow(
            &catalog,
            &WorkflowSelection::default(),
            Some(&pin),
            Purpose::Execution
        )
        .unwrap()
        .unwrap(),
        snapshot
    );
}

#[test]
fn unselected_workflow_has_no_pin() {
    let catalog = WorkflowCatalog::bundled().unwrap();
    assert!(
        resolve_workflow(
            &catalog,
            &WorkflowSelection::default(),
            None,
            Purpose::Execution
        )
        .unwrap()
        .is_none()
    );
    let fallback = WorkflowSelection {
        workflow_default_id: Some("red-team".into()),
        ..Default::default()
    };
    assert!(
        resolve_workflow(&catalog, &fallback, None, Purpose::Execution)
            .unwrap()
            .is_none()
    );
}

#[test]
fn rejects_unscoped_or_invalid_workflow_documents() {
    let base = "---\nid: sample\nversion: '1'\ndescription: Sample\n---\n";
    assert!(parse_workflow(&format!("{base}unscoped")).is_err());
    assert!(parse_workflow(&format!("{base}## Agent: ../unsafe\nbody")).is_err());
    assert!(parse_workflow(&format!("{base}## Common\nfirst\n## Common\nsecond")).is_err());
    let cycle = "---\nid: sample\nversion: '1'\ndescription: Sample\nstages:\n  - id: a\n    specialist: recon\n    depends_on: [b]\n  - id: b\n    specialist: recon\n    depends_on: [a]\n---\n## Common\nbody";
    assert!(parse_workflow(cycle).is_err());
}

#[test]
fn pin_keeps_checkpoint_content_when_catalog_changes() {
    let catalog = WorkflowCatalog::bundled().unwrap();
    let original = catalog.resolve("red-team", Some("1")).unwrap().clone();
    let pin = serde_json::to_string(&original).unwrap();
    let empty = WorkflowCatalog::new([]).unwrap();
    let selection = WorkflowSelection {
        workflow_id: Some("red-team".into()),
        workflow_version: Some("1".into()),
        ..WorkflowSelection::default()
    };
    assert_eq!(
        resolve_workflow(&empty, &selection, Some(&pin), Purpose::Execution)
            .unwrap()
            .unwrap(),
        original
    );
    assert!(resolve_workflow(&empty, &selection, None, Purpose::Execution).is_err());
}
