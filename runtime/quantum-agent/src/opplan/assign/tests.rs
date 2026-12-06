use super::*;
use serde::Deserialize;

#[derive(Deserialize)]
struct Case {
    input_objectives: Vec<Value>,
    input_facts: Vec<Value>,
    existing_ids: HashSet<String>,
    expected_objectives: Option<Vec<Value>>,
    expected_facts: Option<Vec<Value>>,
    issued: Option<Vec<(usize, String)>>,
    error: Option<String>,
}

#[test]
fn python_positional_assignment_cases_match() {
    let cases: Vec<Case> =
        serde_json::from_str(include_str!("../../../fixtures/opplan_assign_cases.json")).unwrap();
    for (index, case) in cases.into_iter().enumerate() {
        let mut serial = 0;
        let actual = assign_ids(
            case.input_objectives,
            case.input_facts,
            &case.existing_ids,
            || {
                serial += 1;
                format!("generated-{serial}")
            },
        );
        if let Some(error) = case.error {
            assert_eq!(actual.err().unwrap(), error, "case {index}");
        } else {
            let assigned = actual.unwrap();
            assert_eq!(
                Some(assigned.objectives),
                case.expected_objectives,
                "case {index} objectives"
            );
            assert_eq!(
                Some(assigned.facts),
                case.expected_facts,
                "case {index} facts"
            );
            assert_eq!(Some(assigned.issued), case.issued, "case {index} issued");
        }
    }
}
