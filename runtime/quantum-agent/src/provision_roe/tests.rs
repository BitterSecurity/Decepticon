//! Compares the command with recorded runs of the Python one.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use serde_json::{Value, json};

use super::{document, publish, run};

const CASES: &str = include_str!("../../fixtures/provision_roe_cases.json");

fn cases() -> Value {
    serde_json::from_str(CASES).unwrap()
}

#[test]
fn documents_are_judged_as_recorded() {
    let recorded = cases();
    let documents = recorded["documents"].as_array().unwrap();
    assert!(documents.len() > 200);
    let mut wrong = Vec::new();
    for case in documents {
        let text = case[1].as_str().unwrap();
        let actual = Value::from(document::check(text.as_bytes()).err());
        if actual != case[2] {
            wrong.push(format!("{}: {actual}\n  not {}", case[0], case[2]));
        }
    }
    assert!(
        wrong.is_empty(),
        "{} wrong:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

#[test]
fn an_oversized_document_is_refused_before_it_is_read() {
    let error = document::check(&vec![b' '; 1_048_577]).unwrap_err();
    assert_eq!(cases()["too_large"], error);
    let error = document::check(&vec![b' '; 1_048_576]).unwrap_err();
    assert_eq!(error, "Invalid RoE: malformed JSON document.");
}

fn write_input(root: &Path, name: &str, content: &Value) {
    let path = root.join(name);
    if name.ends_with('/') {
        return fs::create_dir_all(path).unwrap();
    }
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    if let Some(target) = content["link"].as_str() {
        return std::os::unix::fs::symlink(target, path).unwrap();
    }
    fs::write(&path, content.as_str().unwrap()).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
}

fn files(root: &Path, dir: &Path, found: &mut BTreeMap<String, Value>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path
            .strip_prefix(root)
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned();
        if let Ok(target) = fs::read_link(&path) {
            found.insert(name, format!("link:{}", target.display()).into());
        } else if path.is_dir() {
            files(root, &path, found);
        } else {
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            let text = fs::read_to_string(&path).unwrap();
            found.insert(name, json!([format!("0o{mode:o}"), text]));
        }
    }
}

fn check_run(case: &Value) {
    let dir = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    for (name, content) in case["files"].as_object().unwrap() {
        write_input(&root, name, content);
    }
    let place = |text: &str| text.replace("{root}", root.to_str().unwrap());
    let mask = |text: Vec<u8>| {
        let text = String::from_utf8(text).unwrap();
        text.replace(root.to_str().unwrap(), "{root}")
    };
    let args = case["args"].as_array().unwrap().iter();
    let args: Vec<_> = args.map(|arg| place(arg.as_str().unwrap())).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run(&args, &mut out, &mut err).unwrap();
    let (out, err) = (mask(out), mask(err));
    let name = &case["name"];
    assert_eq!(case["code"], code, "{name}: {err}");
    assert_eq!(case["stdout"], out, "{name}");
    let message = err
        .split_once("\nError: ")
        .map(|(_, message)| message.trim_end());
    assert_eq!(case["error"], Value::from(message), "{name}");
    let mut after = BTreeMap::new();
    files(&root, &root, &mut after);
    assert_eq!(case["after"], json!(after), "{name}");
}

#[test]
fn runs_match_the_recorded_ones() {
    let recorded = cases();
    let runs = recorded["runs"].as_array().unwrap();
    assert!(runs.len() >= 19);
    runs.iter().for_each(check_run);
}

#[test]
fn a_document_that_appears_first_is_kept() {
    let plan = tempfile::tempdir().unwrap();
    let destination = plan.path().join("roe.json");
    fs::write(
        &destination,
        "authorization installed by another provisioner",
    )
    .unwrap();
    let error = publish(b"{}", plan.path(), &destination).unwrap_err();
    assert!(error.contains("File exists"), "{error}");
    let kept = fs::read_to_string(&destination).unwrap();
    assert_eq!(kept, "authorization installed by another provisioner");
    assert_eq!(fs::read_dir(plan.path()).unwrap().count(), 1);
}
