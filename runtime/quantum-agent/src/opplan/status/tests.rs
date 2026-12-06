use super::*;
use serde::Deserialize;

#[derive(Deserialize)]
struct Case {
    name: String,
    objectives: Vec<Value>,
    engagement_name: String,
    threat_profile: String,
    status_ready_ids: Option<Vec<String>>,
    max_rows: isize,
    expected: String,
}

#[test]
fn matches_recorded_python_opplan_status_blocks() {
    let cases: Vec<Case> =
        serde_json::from_str(include_str!("../../../fixtures/opplan_status_cases.json"))
            .expect("recorded Python cases");
    for case in cases {
        let actual = format_status(
            &case.objectives,
            &case.engagement_name,
            &case.threat_profile,
            case.status_ready_ids.as_deref(),
            case.max_rows,
        );
        assert_eq!(actual, case.expected, "{}", case.name);
    }
}
