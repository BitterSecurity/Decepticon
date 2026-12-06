use super::*;
use serde::Deserialize;

#[derive(Deserialize)]
struct Case {
    name: String,
    objectives: Vec<Objective>,
    facts: Vec<PlanFact>,
    issues: Vec<GraphIssue>,
    status_ready_ids: Vec<String>,
}

#[test]
fn python_graph_inspection_cases_match() {
    let cases: Vec<Case> =
        serde_json::from_str(include_str!("../../../fixtures/opplan_graph_cases.json"))
            .expect("Python-recorded OPPLAN graph cases");
    assert_eq!(cases.len(), 15);
    for case in cases {
        let actual = inspect_plan(&case.objectives, &case.facts);
        assert_eq!(actual.issues, case.issues, "{} issues", case.name);
        assert_eq!(
            actual.status_ready_ids, case.status_ready_ids,
            "{} frontier",
            case.name
        );
    }
}

#[test]
fn fact_gate_describes_unmet_evidence() {
    let target: Objective = serde_json::from_value(serde_json::json!({
        "id": "OBJ", "phase": "recon", "title": "Inspect", "description": "Inspect",
        "acceptance_criteria": ["Evidence"], "priority": 1,
        "required_fact_ids": ["FACT"]
    }))
    .expect("objective");
    let producer: Objective = serde_json::from_value(serde_json::json!({
        "id": "PRODUCER", "phase": "recon", "title": "Gather", "description": "Gather",
        "acceptance_criteria": ["Evidence"], "priority": 1, "status": "completed"
    }))
    .expect("producer");
    let fact = PlanFact {
        id: "FACT".into(),
        producer_id: "PRODUCER".into(),
        summary: "Observed".into(),
        evidence_refs: vec![],
        verified: false,
    };
    let by_id = HashMap::from([("OBJ", &target), ("PRODUCER", &producer)]);
    let facts = HashMap::from([("FACT", &fact)]);
    assert_eq!(unmet_prerequisites(&target, &by_id, &facts), ["fact:FACT"]);
}
