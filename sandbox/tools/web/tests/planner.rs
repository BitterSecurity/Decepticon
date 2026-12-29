use decepticon_sandbox_web::planner::{Candidate, DeviceClass, PriorityRoute, build_plan};
use decepticon_sandbox_web::waf_detector::{DetectionHit, ProfileCatalog};
use serde::Deserialize;
use std::collections::HashMap;

#[derive(Deserialize)]
struct Fixture {
    catalogs: HashMap<String, serde_json::Value>,
    cases: Vec<PythonCase>,
}

#[derive(Deserialize)]
struct PythonCase {
    name: String,
    url: String,
    catalog: String,
    hits: Vec<String>,
    device_class: DeviceClass,
    probe_impersonate: String,
    probe_referer: String,
    priority: Option<PriorityRoute>,
    expected: Vec<Candidate>,
}

#[test]
fn fixed_python_planner_outputs_match() {
    let fixture: Fixture =
        serde_json::from_str(include_str!("fixtures/planner_python.json")).unwrap();
    assert_eq!(fixture.cases.len(), 9);
    for case in fixture.cases {
        let yaml = serde_yaml_ng::to_string(&fixture.catalogs[&case.catalog]).unwrap();
        let catalog = ProfileCatalog::from_yaml(&yaml);
        assert!(catalog.load_warning.is_none(), "{}: YAML parse", case.name);
        let hits: Vec<_> = case
            .hits
            .into_iter()
            .map(|profile_id| DetectionHit {
                profile_id,
                confidence: 1.0,
                signals: Vec::new(),
            })
            .collect();
        let actual = build_plan(
            &case.url,
            &hits,
            &catalog,
            case.device_class,
            &case.probe_impersonate,
            &case.probe_referer,
            case.priority.as_ref(),
        )
        .unwrap();
        assert_eq!(actual, case.expected, "{}", case.name);
    }
}
