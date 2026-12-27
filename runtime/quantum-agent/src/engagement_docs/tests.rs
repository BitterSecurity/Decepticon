//! Replays `packages/decepticon/tests/unit/core/test_rust_document_parity.py`.

use quantum_agent_harness::prelude::Fail;
use serde::Serialize;
use serde_json::{Map, Value, json};

use super::*;
use crate::pydantic::validate;
use crate::python_tool::parity::assert_units;

const FIXTURE: &str = include_str!("../../fixtures/parity-units/engagement_docs.json");

/// The dump of a model, or that Python refuses the value. The wording differs.
fn dump<T: Field + Serialize>(value: &Value) -> Value {
    let mut dumped = match validate::<T>(value) {
        Ok(model) => serde_json::to_value(model).unwrap(),
        Err(Fail::Py("ValidationError", _)) => json!("<ValidationError>"),
        Err(other) => panic!("not a validation error: {other:?}"),
    };
    // The recorder also hides the time at which a document was made.
    if value.get("last_updated").is_none()
        && let Some(updated) = dumped.get_mut("last_updated")
    {
        let format = "%Y-%m-%dT%H:%M:%S%.f";
        chrono::NaiveDateTime::parse_from_str(updated.as_str().unwrap(), format).unwrap();
        *updated = json!("<now>");
    }
    json!({"returns": dumped})
}

fn model(args: &Value) -> Value {
    let value = &args["value"];
    match args["model"].as_str().unwrap() {
        "Finding" => dump::<Finding>(value),
        "AttackPath" => dump::<AttackPath>(value),
        "RoE" => dump::<RoE>(value),
        "CONOPS" => dump::<Conops>(value),
        "DeconflictionPlan" => dump::<DeconflictionPlan>(value),
        "ThreatProfile" => dump::<ThreatProfile>(value),
        "CleanupPlan" => dump::<CleanupPlan>(value),
        "AbortPlan" => dump::<AbortPlan>(value),
        "ContactPlan" => dump::<ContactPlan>(value),
        "DataHandlingPlan" => dump::<DataHandlingPlan>(value),
        other => panic!("no model {other}"),
    }
}

/// Saves a bundle and gives the paths, and the exact text of every file made.
fn save(args: &Value) -> Value {
    let root = tempfile::tempdir().unwrap();
    let shown = root.path().to_str().unwrap();
    let bundle: EngagementBundle = validate(&args["bundle"]).unwrap();
    let paths = bundle.save(&format!("{shown}{}", args["dir"].as_str().unwrap()));
    let paths: Map<_, _> = paths
        .unwrap()
        .into_iter()
        .map(|(name, path)| (name, json!(path.replace(shown, "<root>"))))
        .collect();
    let mut files = Vec::new();
    let mut folders = vec![root.path().to_owned()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
            } else {
                let name = path.to_str().unwrap().replace(shown, "<root>");
                files.push((name, std::fs::read_to_string(path).unwrap()));
            }
        }
    }
    files.sort();
    json!({"returns": {"paths": paths, "order": paths.keys().collect::<Vec<_>>(), "files": files}})
}

#[test]
fn documents_match_recorded_python_results() {
    assert_units(FIXTURE, |name, args| match name {
        "model" => model(args),
        _ => save(args),
    });
}

#[test]
fn an_error_names_the_first_bad_field() {
    let error = |value: Value| match validate::<AbortPlan>(&value) {
        Err(Fail::Py(kind, message)) => (kind, message),
        other => panic!("accepted: {other:?}"),
    };
    let trigger = json!({"condition": "c", "severity": "bad", "response_action": "r"});
    let nested = json!({"engagement_name": "e", "halt_triggers": [trigger]});
    let expected = "halt_triggers.0.severity: Input should be one of the allowed values";
    assert_eq!(error(nested), ("ValidationError", expected.into()));
    let missing = "engagement_name: Field required";
    assert_eq!(error(json!({})), ("ValidationError", missing.into()));
}

#[test]
fn save_reports_a_folder_that_cannot_be_made() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("file");
    std::fs::write(&file, "").unwrap();
    let recorded = crate::python_tool::parity::read_fixture(FIXTURE);
    let bundle = &recorded["units"]["save"][0]["args"]["bundle"];
    let bundle: EngagementBundle = validate(bundle).unwrap();
    let error = bundle.save(file.to_str().unwrap()).unwrap_err();
    assert!(
        matches!(error, Fail::Py("NotADirectoryError", _)),
        "{error:?}"
    );
}
