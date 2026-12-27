//! Replays recorded runs of Python's `decepticon-cli auth`.

use std::collections::HashMap;
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Value, json};

use super::super::{Console, run};
use crate::model_provider::loopback::Loopback;
use crate::python_tool::parity::read_fixture;

const CASES: &str = include_str!("../../../fixtures/parity-units/llm_auth_cli.json");

static TIME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^\d{4}-\d\d-\d\d \d\d:\d\d:\d\d,\d{3} ").unwrap());

fn write(path: &Path, content: &Value, place: &dyn Fn(&str) -> String) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let bytes = match content {
        Value::String(text) => place(text).into_bytes(),
        bytes => serde_json::from_value(bytes.clone()).unwrap(),
    };
    std::fs::write(path, bytes).unwrap();
}

/// As `_brief` in the recorder.
fn brief(report: &str) -> Value {
    let mut report: Value = serde_json::from_str(report).unwrap();
    let methods = report["methods"].as_array().unwrap();
    let told = |method: &&Value| {
        method["configured"] == true || !method["detail"].as_str().unwrap().starts_with("set ")
    };
    let row = |method: &Value| {
        json!([
            method["method"],
            method["configured"],
            method["in_priority"],
            method["detail"]
        ])
    };
    report["methods"] = methods.iter().filter(told).map(row).collect();
    report
}

async fn replay(case: &Value) -> Value {
    let default = json!([{"json": {}}]);
    let server = Loopback::start(case.get("replies").unwrap_or(&default)).await;
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let (root, port) = (root.to_str().unwrap(), server.port.to_string());
    let place = |text: &str| text.replace("{root}", root).replace("{port}", &port);
    for (name, content) in case["files"].as_object().unwrap() {
        write(&Path::new(root).join(name), content, &place);
    }
    let mut env = HashMap::from([("HOME".to_owned(), root.to_owned())]);
    for (name, value) in case["env"].as_object().unwrap() {
        env.insert(name.clone(), place(value.as_str().unwrap()));
    }
    let given = case["args"].as_array().unwrap().iter();
    let args = given.map(|arg| place(arg.as_str().unwrap()));
    let args: Vec<_> = std::iter::once("auth".to_owned()).chain(args).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut console = Console {
        out: &mut out,
        err: &mut err,
        env,
    };
    let code = run(&args, &mut console).await.unwrap();
    let text = |bytes| {
        let text = String::from_utf8(bytes).unwrap();
        text.replace(root, "{root}").replace(&port, "{port}")
    };
    let (out, err) = (text(out), text(err));
    let paths: Vec<_> = server
        .seen()
        .iter()
        .map(|seen| seen["path"].clone())
        .collect();
    json!({
        "code": code,
        "stdout": if case["brief"] == true { brief(&out) } else { out.into() },
        "stderr": TIME.replace_all(&err, "{time} "),
        "requests": paths,
    })
}

#[tokio::test]
async fn runs_match_python() {
    let recorded = read_fixture(CASES);
    let cases = recorded["cases"].as_array().unwrap();
    assert!(cases.len() > 85);
    let mut wrong = Vec::new();
    for case in cases {
        let actual = replay(case).await;
        if actual != case["expected"] {
            let expected = &case["expected"];
            wrong.push(format!("{}: {actual}\n  not {expected}", case["name"]));
        }
    }
    assert!(
        wrong.is_empty(),
        "{} wrong:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}
