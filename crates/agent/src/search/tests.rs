use super::*;
use serde::Deserialize;
use serde_json::json;

#[derive(Deserialize)]
struct PythonCases {
    session: SearchSession,
    events: SearchEvents,
    current_events: SearchEvents,
    reviewed: SearchSession,
    objectives: Vec<SearchObjective>,
    facts: Vec<SearchFact>,
    ready: Vec<String>,
    receipt: SearchReceipt,
    conflict_error: String,
}

fn python_cases() -> PythonCases {
    serde_json::from_str(include_str!("../../fixtures/search_policy_cases.json")).unwrap()
}

#[test]
fn python_checkpoint_records_round_trip() {
    let fixture = python_cases();
    let session = fixture.session;
    let receipt = fixture.receipt;
    assert_eq!(
        serde_json::from_str::<SearchSession>(&serde_json::to_string(&session).unwrap()).unwrap(),
        session
    );
    assert_eq!(
        serde_json::from_str::<SearchReceipt>(&serde_json::to_string(&receipt).unwrap()).unwrap(),
        receipt
    );
    assert_eq!(session.status, SearchStatus::Searching);
    assert_eq!(receipt.disposition, Disposition::GoalMet);
}

#[test]
fn python_search_events_and_review_match() {
    let fixture = python_cases();
    let current = current_events(&fixture.session, &fixture.events);
    assert_eq!(current, fixture.current_events);
    assert_eq!(
        current.keys().map(String::as_str).collect::<Vec<_>>(),
        ["run-1:task-b", "run-1:task-a"]
    );
    let reviewed = review_plan(&fixture.session, &fixture.events, 3).unwrap();
    assert_eq!(reviewed, fixture.reviewed);
    assert_eq!(
        review_plan(&fixture.session, &fixture.events, 0)
            .unwrap_err()
            .to_string(),
        "search review cannot use an older OPPLAN"
    );
}

#[test]
fn python_ready_objective_order_matches() {
    let fixture = python_cases();
    assert_eq!(
        ready_objectives(&fixture.objectives, &fixture.facts),
        fixture.ready
    );
}

#[test]
fn parallel_receipts_merge_without_reassignment() {
    let fixture = python_cases();
    let left = SearchEvents::from_iter([
        ("run-1:task-b".into(), "OBJ-B".into()),
        ("run-1:task-a".into(), "OBJ-A".into()),
    ]);
    let same = SearchEvents::from_iter([("run-1:task-a".into(), "OBJ-A".into())]);
    let merged = merge_search_events(Some(&left), Some(&same)).unwrap();
    assert_eq!(merged, left);
    let conflict = SearchEvents::from_iter([("run-1:task-a".into(), "OBJ-C".into())]);
    assert_eq!(
        merge_search_events(Some(&left), Some(&conflict))
            .unwrap_err()
            .to_string(),
        fixture.conflict_error
    );
}

#[test]
fn schema_version_and_dispatch_budget_reject_invalid_checkpoint() {
    let fixture = python_cases();
    let mut session = serde_json::to_value(&fixture.session).unwrap();
    session["schema_version"] = json!(1);
    assert!(serde_json::from_value::<SearchSession>(session).is_err());
    let mut session = serde_json::to_value(&fixture.session).unwrap();
    session["max_dispatches"] = json!(0);
    assert!(serde_json::from_value::<SearchSession>(session).is_err());
    let mut receipt = serde_json::to_value(&fixture.receipt).unwrap();
    receipt["schema_version"] = json!(3);
    assert!(serde_json::from_value::<SearchReceipt>(receipt).is_err());
}

#[test]
fn terminal_candidate_status_text_matches_python_join() {
    let expected = format!(
        "{}, or {}",
        TERMINAL_CANDIDATE_STATUSES[..TERMINAL_CANDIDATE_STATUSES.len() - 1].join(", "),
        TERMINAL_CANDIDATE_STATUSES[TERMINAL_CANDIDATE_STATUSES.len() - 1]
    );
    assert_eq!(TERMINAL_CANDIDATE_STATUS_TEXT, expected);
}

#[test]
fn missing_optional_session_fields_use_python_defaults() {
    let session: SearchSession = serde_json::from_value(json!({
        "thread_id":"t","run_id":"r","started_at":"now"
    }))
    .unwrap();
    assert_eq!(
        session,
        SearchSession::new("t".into(), "r".into(), "now".into())
    );
    assert_eq!(serde_json::to_value(&session).unwrap()["schema_version"], 2);
}
