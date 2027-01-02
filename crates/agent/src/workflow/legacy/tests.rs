use super::*;
use crate::workflow::WorkflowCatalog;
use serde_json::json;

#[test]
fn identifies_only_unbound_legacy_plans() {
    let state = |value: Value| value.as_object().unwrap().clone();
    assert!(!unbound_checkpoint(&state(json!({}))));
    assert!(!unbound_checkpoint(&state(json!({"objectives":[]}))));
    assert!(unbound_checkpoint(&state(json!({
        "objectives":[{"id":"OBJ-1","workflow_stage":null}]
    }))));
    assert!(!unbound_checkpoint(&state(json!({
        "objectives":[{"id":"OBJ-1","workflow_stage":"recon"}]
    }))));
    assert!(!unbound_checkpoint(&state(json!({
        "objectives":[{"id":"OBJ-1"}],
        "workflow_task_bindings":{"OBJ-1":"recon"}
    }))));
}

#[test]
fn legacy_pin_retains_policy_but_has_no_new_stage_obligations() {
    let catalog = WorkflowCatalog::bundled().unwrap();
    for (id, expected_hash) in [
        (
            "red-team",
            "7c5deb57cdad2de986056803aab68b9589b63312c358e8d79dadceafb754e7c0",
        ),
        (
            "pentest",
            "90097f0cc9c7bff3692d877d5f099ba6e9a29e787aa1c104009fb5b623e628b1",
        ),
        (
            "bug-bounty",
            "790cdc0b02b41cdfe16b51d1dec925dd4c183d18e7d029f006bb5cb36c1ea1b1",
        ),
        (
            "vulnerability-research",
            "551b58e14f43da47a4d463e655bd8d48637aabfebece79d1489a4554a23e8d6d",
        ),
    ] {
        let selected = catalog.resolve(id, None).unwrap();
        let legacy = legacy_snapshot(selected).unwrap();
        let document = legacy.validate().unwrap();
        assert_eq!(legacy.id, selected.id);
        assert_eq!(legacy.version, format!("{}-legacy", selected.version));
        assert_eq!(legacy.sha256, expected_hash, "{id}");
        assert!(document.metadata.stages.is_empty());
        assert!(document.metadata.search_goal.is_none());
        assert!(
            document
                .common
                .starts_with("This checkpoint predates workflow stage bindings.")
        );
        assert!(
            document
                .common
                .contains(&selected.validate().unwrap().common)
        );
        assert!(
            document
                .compile("recon")
                .unwrap()
                .contains("<workflow-contract>")
        );
    }
}
