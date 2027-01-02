use super::*;
use serde::Deserialize;

#[derive(Deserialize)]
struct AnnotationCase {
    tactic_id: String,
    technique_ids: Vec<String>,
    value: Option<Value>,
    error: Option<String>,
}

#[derive(Deserialize)]
struct RowCase {
    rows: Vec<Value>,
    value: Option<Vec<Value>>,
    error: Option<String>,
}

#[derive(Deserialize)]
struct Cases {
    annotations: Vec<AnnotationCase>,
    rows: Vec<RowCase>,
}

#[test]
fn catalog_mappings_match_python_recordings() {
    let cases: Cases =
        serde_json::from_str(include_str!("../../../fixtures/opplan_attack_cases.json")).unwrap();
    for (index, case) in cases.annotations.into_iter().enumerate() {
        let actual = canonical_annotation(&case.tactic_id, &case.technique_ids);
        match (case.value, case.error) {
            (Some(expected), None) => assert_eq!(
                serde_json::to_value(actual.unwrap()).unwrap(),
                expected,
                "annotation {index}"
            ),
            (None, Some(expected)) => {
                assert_eq!(actual.unwrap_err(), expected, "annotation {index}")
            }
            _ => panic!("invalid annotation case {index}"),
        }
    }
    for (index, case) in cases.rows.into_iter().enumerate() {
        let actual = canonicalize_rows(case.rows, &HashMap::new());
        match (case.value, case.error) {
            (Some(expected), None) => assert_eq!(actual.unwrap(), expected, "rows {index}"),
            (None, Some(expected)) => assert_eq!(actual.unwrap_err(), expected, "rows {index}"),
            _ => panic!("invalid row case {index}"),
        }
    }
}
