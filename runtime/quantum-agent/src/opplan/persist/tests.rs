use super::*;
use serde::Deserialize;
use std::sync::Arc;

use crate::engagement_backend::EngagementBackend;
use quantum_agent_harness::prelude::{BackendRef, StateBackend};
use serde_json::json;

#[derive(Deserialize)]
struct Case {
    plan: Opplan,
    saved_at: String,
    expected: String,
}

#[test]
fn python_opplan_file_layout_matches() {
    let cases: Vec<Case> =
        serde_json::from_str(include_str!("../../../fixtures/opplan_file_cases.json"))
            .expect("recorded Python files");
    for (index, case) in cases.into_iter().enumerate() {
        assert_eq!(
            file_text(&case.plan, &case.saved_at).unwrap(),
            case.expected,
            "file case {index}"
        );
    }
}

#[test]
fn missing_file_detection_matches_python_revision_guard() {
    assert!(is_missing("file_not_found: /workspace/plan/opplan.json"));
    assert!(is_missing("File '/workspace/plan/opplan.json' not found"));
    assert!(!is_missing("permission denied"));
}

#[tokio::test]
async fn state_backend_writes_then_checks_disk_revision_before_edit() {
    let backend: BackendRef = Arc::new(EngagementBackend::new(Arc::new(StateBackend), false));
    let mut plan = Opplan {
        engagement_name: "demo".into(),
        threat_profile: "apt-x".into(),
        objectives: Vec::new(),
        revision: 1,
        facts: Vec::new(),
    };
    let input = json!({"workspace_path":"/workspace/run-a"});
    let files = save(&backend, &input, None, None, &plan, 0)
        .await
        .expect("first save")
        .expect("state backend files");
    let saved: Value = serde_json::from_str(
        files["/workspace/run-a/plan/opplan.json"]["content"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(saved["schema_version"], "2");
    assert_eq!(saved["revision"], 1);
    assert_eq!(saved["summary"]["total"], 0);

    let state = json!({"workspace_path":"/workspace/run-a","files":files});
    plan.revision = 2;
    let changed = save(&backend, &state, None, None, &plan, 1)
        .await
        .expect("revision two")
        .expect("changed file");
    let edited: Value = serde_json::from_str(
        changed["/workspace/run-a/plan/opplan.json"]["content"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(edited["revision"], 2);
    assert_eq!(
        save(&backend, &state, None, None, &plan, 0)
            .await
            .unwrap_err(),
        "OPPLAN changed on disk: expected revision 0, found 1"
    );
    assert_eq!(
        save(&backend, &json!({}), None, None, &plan, 0)
            .await
            .unwrap_err(),
        "No engagement workspace backend is configured"
    );
}
