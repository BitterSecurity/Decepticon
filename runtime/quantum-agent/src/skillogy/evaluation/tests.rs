use std::collections::VecDeque;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::http::{HeaderMap, StatusCode, Uri};
use regex::Regex;

use super::*;
use crate::cli::Console;
use crate::python_tool::parity::read_fixture;

fn fixture() -> Value {
    read_fixture(include_str!(
        "../../../fixtures/parity-units/skillogy_evaluation.json"
    ))
}

fn cases<'a>(fixture: &'a Value, name: &str) -> &'a [Value] {
    let cases = fixture[name].as_array().unwrap();
    assert!(!cases.is_empty(), "{name}");
    cases
}

fn suite(fixture: &Value) -> EvaluationSuite {
    EvaluationSuite::from_json(&fixture["suite"].to_string()).unwrap()
}

/// The text without measured times.
fn without_times(text: &str) -> String {
    let time = Regex::new(r#"("(?:p95_latency_ms|latency_ms)": )[\d.e-]+"#).unwrap();
    time.replace_all(text, "${1}0.0").into_owned()
}

fn error_message(error: Fail, kind: &str) -> String {
    match error {
        Fail::Py(found, message) if found == kind => message,
        other => panic!("{other:?} is no {kind}"),
    }
}

fn validation_text(errors: &Value) -> String {
    let errors = errors.as_array().unwrap();
    let plural = if errors.len() == 1 { "" } else { "s" };
    let mut text = format!(
        "{} validation error{plural} for EvaluationSuite",
        errors.len()
    );
    for error in errors {
        let (place, message) = (error[0].as_str().unwrap(), error[1].as_str().unwrap());
        if !place.is_empty() {
            text.push_str(&format!("\n{place}"));
        }
        text.push_str(&format!("\n  {message}"));
    }
    text
}

#[test]
fn datasets_match_recorded_python_results() {
    let fixture = fixture();
    for case in cases(&fixture, "datasets") {
        let text = case["text"].as_str().unwrap();
        match EvaluationSuite::from_json(text) {
            Ok(suite) => {
                let cases = suite.cases.iter().map(|case| {
                    json!({
                        "id": case.id,
                        "query": case.query,
                        "allowed_path_prefixes": case.allowed_path_prefixes,
                        "expected_paths": case.expected_paths,
                        "forbidden_paths": case.forbidden_paths,
                        "abstain": case.abstain,
                    })
                });
                let found = json!({"version": 1, "cases": cases.collect::<Vec<_>>()});
                assert_eq!(found, case["suite"], "{text}");
            }
            Err(error) => {
                assert!(case["errors"].is_array(), "{text}: {error:?}");
                let message = error_message(error, "ValidationError");
                assert_eq!(message, validation_text(&case["errors"]), "{text}");
            }
        }
    }
    for case in cases(&fixture, "invalid_json") {
        assert_eq!(case["count"], 1);
        let error = EvaluationSuite::from_json(case["text"].as_str().unwrap()).unwrap_err();
        let message = error_message(error, "ValidationError");
        let start = "1 validation error for EvaluationSuite\n  Invalid JSON: ";
        assert!(message.starts_with(start), "{message}");
    }
}

struct Backend<'a> {
    hits: &'a Value,
    bodies: &'a Value,
    calls: Mutex<Vec<Value>>,
}

impl EvaluationBackend for Backend<'_> {
    async fn find_skill(
        &self,
        query: &str,
        limit: usize,
        allowed: &[String],
    ) -> Result<Vec<Value>, Fail> {
        let call = json!(["find", query, limit, allowed]);
        self.calls.lock().unwrap().push(call);
        let hits = self.hits.get(query).and_then(Value::as_array);
        Ok(hits.cloned().unwrap_or_default())
    }

    async fn load_skill(
        &self,
        path: &str,
        allowed: &[String],
    ) -> Result<Option<Map<String, Value>>, Fail> {
        self.calls
            .lock()
            .unwrap()
            .push(json!(["load", path, allowed]));
        Ok(self.bodies[path].as_object().cloned())
    }
}

#[tokio::test]
async fn evaluations_match_recorded_python_results() {
    let fixture = fixture();
    let suite = suite(&fixture);
    for case in cases(&fixture, "evaluations") {
        let backend = Backend {
            hits: &case["hits"],
            bodies: &fixture["bodies"],
            calls: Mutex::new(Vec::new()),
        };
        match evaluate_suite(&backend, &suite, "abc123").await {
            Ok(report) => assert_eq!(without_times(&report.to_json()), case["report"]),
            Err(error) => assert_eq!(error_message(error, "ValueError"), case["error"]),
        }
        assert_eq!(json!(*backend.calls.lock().unwrap()), case["calls"]);
    }
}

#[test]
fn percentiles_match_recorded_python_results() {
    for case in cases(&fixture(), "percentiles") {
        let values = serde_json::from_value(case[0].clone()).unwrap();
        assert_eq!(json!(percentile_95(values)), case[1], "{}", case[0]);
    }
}

#[test]
fn the_shipped_dataset_names_existing_skills() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let dataset = fs::read_to_string(root.join("benchmark/skillogy/cases-v1.json")).unwrap();
    let suite = EvaluationSuite::from_json(&dataset).unwrap();
    let skills = root.join("packages/decepticon/decepticon/skills");
    validate_dataset_paths(&suite, &skills).unwrap();
    assert_eq!(suite.cases.len(), 18);
    assert_eq!(suite.cases.iter().filter(|case| case.abstain).count(), 3);
}

#[test]
fn a_dataset_path_must_stay_in_the_skill_tree() {
    let directory = tempfile::tempdir().unwrap();
    let skills = directory.path().join("skills");
    fs::create_dir_all(&skills).unwrap();
    fs::write(directory.path().join("SKILL.md"), "").unwrap();
    let case = EvaluationCase {
        id: "x".into(),
        expected_paths: vec!["/skills/../SKILL.md".into()],
        ..EvaluationCase::default()
    };
    let suite = EvaluationSuite { cases: vec![case] };
    let error = validate_dataset_paths(&suite, &skills).unwrap_err();
    assert_eq!(
        error_message(error, "ValueError"),
        "case x: skill does not exist: /skills/../SKILL.md"
    );
}

/// Serves the replies in order and notes the requests.
async fn serve(replies: &Value) -> (String, Arc<Mutex<Vec<Value>>>) {
    let waiting: VecDeque<Value> = replies.as_array().cloned().unwrap_or_default().into();
    let waiting = Arc::new(Mutex::new(waiting));
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = requests.clone();
    let app = Router::new().fallback(
        move |uri: Uri, headers: HeaderMap, body: String| async move {
            let key = headers
                .get("authorization")
                .map(|key| key.to_str().unwrap());
            let body: Value = serde_json::from_str(&body).unwrap();
            seen.lock().unwrap().push(json!([uri.path(), key, body]));
            let reply = waiting.lock().unwrap().pop_front().unwrap();
            let status = StatusCode::from_u16(reply[0].as_u64().unwrap() as u16).unwrap();
            (status, reply[1].as_str().unwrap().to_owned())
        },
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, requests)
}

fn write_tree(root: &Path, suite: &EvaluationSuite) {
    for case in &suite.cases {
        for path in case.expected_paths.iter().chain(&case.forbidden_paths) {
            let skill = path.replacen("/skills", "tree", 1);
            let skill = root.join(skill);
            fs::create_dir_all(skill.parent().unwrap()).unwrap();
            fs::write(skill, "").unwrap();
        }
    }
}

#[tokio::test]
async fn commands_match_recorded_python_runs() {
    let fixture = fixture();
    for case in cases(&fixture, "commands") {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().to_str().unwrap();
        write_tree(directory.path(), &suite(&fixture));
        fs::write(
            directory.path().join("cases.json"),
            fixture["suite"].to_string(),
        )
        .unwrap();
        let (url, requests) = serve(&case["replies"]).await;
        let fill = |text: &Value| {
            let text = text.as_str().unwrap().replace("<url>", &url);
            text.replace("<dataset>", "<root>/cases.json")
                .replace("<skills>", "<root>/tree")
                .replace("<root>", root)
        };
        let args: Vec<_> = case["args"].as_array().unwrap().iter().map(fill).collect();
        let env = case["env"].as_object().into_iter().flatten();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let mut console = Console {
            out: &mut out,
            err: &mut err,
            env: env
                .map(|(name, value)| (name.clone(), fill(value)))
                .collect(),
        };
        let code = cli::run(&args, &mut console).await.unwrap();
        let text = |bytes: Vec<u8>| String::from_utf8(bytes).unwrap();
        let found = json!({
            "code": code,
            "stdout": without_times(&text(out)),
            "stderr": text(err).replace(root, "<root>"),
            "requests": *requests.lock().unwrap(),
        });
        assert_eq!(found, case["expected"], "{args:?}");
    }
}
