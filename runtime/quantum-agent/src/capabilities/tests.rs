//! Replays `packages/decepticon/tests/unit/capabilities/test_rust_capability_parity.py`.

use std::collections::HashSet;
use std::path::Path;

use quantum_agent_harness::prelude::Fail;
use serde_json::{Value, json};

use super::evidence::{EvidenceValidation, validate_evidence, validate_evidence_files};
use super::scorecards::{build_scorecards, load_evaluation_records};
use crate::python_tool::parity::{assert_units, outcome};

const FIXTURE: &str = include_str!("../../fixtures/parity-units/capabilities.json");

fn texts(value: &Value) -> Vec<String> {
    let texts = value.as_array().unwrap().iter();
    texts.map(|text| text.as_str().unwrap().into()).collect()
}

fn described(found: &EvidenceValidation) -> Value {
    json!({
        "validated": found.validated,
        "success": found.success_matches,
        "negative": found.negative_matches,
        "noise": found.noise_matches,
        "errors": found.errors,
        "reason": found.reason(),
    })
}

fn write(root: &Path, files: &Value) {
    for (name, content) in files.as_object().unwrap() {
        let path = root.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let bytes = content.as_array().map(|bytes| {
            let bytes = bytes.iter().map(|byte| byte.as_u64().unwrap() as u8);
            bytes.collect::<Vec<_>>()
        });
        let text = || content.as_str().unwrap().as_bytes().to_vec();
        std::fs::write(path, bytes.unwrap_or_else(text)).unwrap();
    }
}

fn evidence(args: &Value) -> Value {
    let (success, negative) = (texts(&args["success"]), texts(&args["negative"]));
    let text = |name: &str| args[name].as_str().unwrap();
    described(&validate_evidence(
        text("positive"),
        text("baseline"),
        &success,
        &negative,
    ))
}

fn evidence_files(args: &Value) -> Result<Value, Fail> {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    write(root.path(), &args["files"]);
    #[cfg(unix)]
    for (link, target) in args["links"].as_object().into_iter().flatten() {
        std::os::unix::fs::symlink(target.as_str().unwrap(), workspace.join(link)).unwrap();
    }
    let path = |name: &str| args[name].as_str().unwrap();
    let (success, negative) = (texts(&args["success"]), texts(&args["negative"]));
    let found = validate_evidence_files(
        &workspace,
        path("positive"),
        path("baseline"),
        &success,
        &negative,
    )?;
    Ok(described(&found))
}

fn scorecards(args: &Value) -> Result<Value, Fail> {
    let root = tempfile::tempdir().unwrap();
    write(root.path(), &json!({"records.jsonl": args}));
    let records = load_evaluation_records(&root.path().join("records.jsonl"))
        .and_then(|records| build_scorecards(&records));
    match records {
        Ok(cards) => Ok(serde_json::to_value(cards).unwrap()),
        Err(Fail::Py(kind, message)) => {
            let shown = root.path().to_str().unwrap();
            Err(Fail::Py(kind, message.replace(shown, "<root>")))
        }
        Err(other) => Err(other),
    }
}

#[test]
fn evidence_and_scorecards_match_recorded_python_results() {
    assert_units(FIXTURE, |name, args| match name {
        "evidence" => outcome(Ok(evidence(args))),
        "evidence_files" => outcome(evidence_files(args)),
        _ => outcome(scorecards(args)),
    });
}

/// Python would search for as long as it takes; giving up must not validate.
#[test]
fn a_search_that_is_given_up_is_an_error() {
    let slow = [r"(a+a+)+\1b".to_owned()];
    let proof = format!("{}!", "a".repeat(200));
    let found = validate_evidence(&proof, "baseline", &slow, &["baseline".into()]);
    assert!(!found.validated);
    assert!(found.errors[0].starts_with("success_patterns[0] could not be searched: "));
}

#[test]
fn held_out_records_cover_every_lane() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../packages/decepticon/tests/fixtures/capabilities/held-out.jsonl");
    let records = load_evaluation_records(&path).unwrap();
    assert!(records.iter().all(|record| record.visible_to_user));
    let lanes: HashSet<_> = records.iter().map(|record| record.lane).collect();
    assert_eq!(
        (lanes.len(), build_scorecards(&records).unwrap().len()),
        (6, 6)
    );
}
