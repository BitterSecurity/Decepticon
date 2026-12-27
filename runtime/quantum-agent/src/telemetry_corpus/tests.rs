use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, Method, Response, Uri};
use serde_json::{Value, json};

use super::redact::{
    FIND_PROMPT, Identifier, Limits, Script, VERIFY_PROMPT, apply_identifiers, parse_json,
    redact_trajectory, text_windows,
};
use super::{dashboard, export, redact};
use crate::cli::Console;
use crate::python_object::Py;
use crate::python_object::codec::one_line;
use crate::python_tool::parity::read_fixture;
use quantum_agent_harness::prelude::Fail;

macro_rules! fixture {
    ($name:literal) => {
        read_fixture(include_str!(concat!(
            "../../fixtures/parity-units/telemetry_",
            $name,
            ".json"
        )))
    };
}

fn cases<'a>(fixture: &'a Value, name: &str) -> &'a [Value] {
    let cases = fixture[name].as_array().unwrap();
    assert!(!cases.is_empty(), "{name}");
    cases
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap()
}

/// Gives each request the first waiting answer that fits it.
struct Server {
    base: String,
    waiting: Mutex<Vec<Value>>,
    requests: Mutex<Vec<Value>>,
}

async fn answer(
    State(server): State<Arc<Server>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: String,
) -> Response<Body> {
    let header = |name: &str| headers.get(name).map(|value| value.to_str().unwrap());
    let path = uri.to_string();
    server.requests.lock().unwrap().push(json!({
        "method": method.as_str(),
        "path": path,
        "authorization": header("authorization"),
        "content_type": header("content-type"),
        "body": body,
    }));
    let mut waiting = server.waiting.lock().unwrap();
    let found = waiting.iter().position(|answer| {
        let parts = answer["match"].as_array().into_iter().flatten();
        let fits = parts.into_iter().all(|part| body.contains(text(part)));
        fits && answer.get("path").is_none_or(|wanted| *wanted == path)
    });
    let answer = match found {
        Some(index) if waiting[index]["repeat"] == true => waiting[index].clone(),
        Some(index) => waiting.remove(index),
        None => json!({"status": 500}),
    };
    let status = answer["status"].as_u64().unwrap_or(200);
    let mut response = Response::builder().status(u16::try_from(status).unwrap());
    if let Some(location) = answer["location"].as_str() {
        response = response.header("location", location.replace("{base}", &server.base));
    }
    let content = answer["body"].as_str().unwrap_or_default().to_owned();
    response.body(Body::from(content)).unwrap()
}

async fn serve(answers: &Value) -> Arc<Server> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server = Arc::new(Server {
        base: format!("http://{}", listener.local_addr().unwrap()),
        waiting: Mutex::new(answers.as_array().cloned().unwrap_or_default()),
        requests: Mutex::default(),
    });
    let app = Router::new().fallback(answer).with_state(server.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    server
}

/// The lines in the recorded order, or sorted if threads finish in any order.
fn arranged(text: &str, unordered: bool) -> String {
    let mut lines: Vec<&str> = text.split('\n').collect();
    if unordered {
        lines.sort_unstable();
    }
    lines.join("\n")
}

fn requests(case: &Value, server: &Server) -> Vec<Value> {
    let prompts = [("<find>", FIND_PROMPT), ("<verify>", VERIFY_PROMPT)];
    let mut requests = server.requests.lock().unwrap().clone();
    for request in &mut requests {
        let mut body = text(&request["body"]).to_owned();
        for (name, prompt) in prompts {
            body = body.replace(&one_line(&prompt.into(), true), &format!("\"{name}\""));
        }
        if text(&request["path"]).ends_with("/insights/") && case["bodies"] != true {
            body = "<insight>".to_owned();
        }
        request["body"] = body.into();
    }
    if case["unordered"] == true {
        requests.sort_by(|left, right| text(&left["body"]).cmp(text(&right["body"])));
    }
    requests
}

/// The files that the command wrote beside the given ones.
fn written_files(case: &Value, directory: &Path, unordered: bool) -> HashMap<String, String> {
    let given = case["files"].as_object();
    let mut files = HashMap::new();
    for entry in fs::read_dir(directory).unwrap() {
        let name = entry.unwrap().file_name().into_string().unwrap();
        if given.is_none_or(|given| !given.contains_key(&name)) {
            let content = fs::read_to_string(directory.join(&name)).unwrap();
            files.insert(name, arranged(&content, unordered));
        }
    }
    files
}

async fn run(case: &Value) -> Value {
    let server = serve(&case["answers"]).await;
    let directory = tempfile::tempdir().unwrap();
    let tmp = directory.path().to_str().unwrap();
    let fill = |value: &Value| {
        let value = text(value).replace("{base}", &server.base);
        value.replace("{tmp}", tmp)
    };
    for (name, content) in case["files"].as_object().into_iter().flatten() {
        fs::write(directory.path().join(name), text(content)).unwrap();
    }
    let env = case["env"].as_object().into_iter().flatten();
    let args = case["args"].as_array().into_iter().flatten();
    let args: Vec<String> = args.map(fill).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut console = Console {
        out: &mut out,
        err: &mut err,
        env: env
            .map(|(name, value)| (name.clone(), fill(value)))
            .collect(),
    };
    let mut input = case["stdin"].as_str().unwrap_or_default().as_bytes();
    let code = match text(&case["script"]) {
        "export_corpus" => match case["page"].as_u64() {
            Some(10_000) | None => export::run(&args, &mut console).await,
            Some(page) => {
                let page = usize::try_from(page).unwrap();
                export::run_paged(&args, &mut console, page).await
            }
        },
        "redact_corpus" => redact::run(&args, &mut console, &mut input).await,
        _ => dashboard::run(&mut console).await,
    };
    let unordered = case["unordered"] == true;
    let clear = |text: Vec<u8>| {
        let text = String::from_utf8(text).unwrap();
        text.replace(&server.base, "{base}").replace(tmp, "{tmp}")
    };
    let files = written_files(case, directory.path(), unordered);
    let err = clear(err);
    let err = err.split_inclusive('\n');
    json!({
        "code": code.unwrap(),
        "stdout": arranged(&clear(out), unordered),
        "stderr": err.filter(|line| !unordered || !line.starts_with("  10/")).collect::<String>(),
        "files": files,
        "requests": requests(case, &server),
    })
}

async fn assert_commands(fixture: &Value) {
    for case in cases(fixture, "commands") {
        let found = run(case).await;
        for part in ["code", "stdout", "stderr", "files", "requests"] {
            assert_eq!(
                found[part], case["expected"][part],
                "{}: {part}",
                case["name"]
            );
        }
    }
}

#[tokio::test]
async fn exports_match_recorded_python_runs() {
    let fixture = fixture!("export");
    for case in cases(&fixture, "timestamps") {
        assert_eq!(export::bump_ms(text(&case[0])), case[1], "{case}");
    }
    assert_commands(&fixture).await;
}

#[tokio::test]
async fn dashboards_match_recorded_python_runs() {
    let fixture = fixture!("dashboard");
    for case in cases(&fixture, "queries") {
        match dashboard::exclude_test_data(text(&case["query"])) {
            Ok(query) => assert_eq!(query, case["result"], "{case}"),
            Err(Fail::Py("AssertionError", message)) => assert_eq!(message, case["error"]),
            Err(error) => panic!("{case}: {error:?}"),
        }
    }
    assert_commands(&fixture).await;
}

#[tokio::test]
async fn redaction_commands_match_recorded_python_runs() {
    assert_commands(&fixture!("redact")).await;
}

fn steps(case: &Value) -> Result<Vec<Py>, Fail> {
    Py::from(&case["steps"]).items()
}

#[test]
fn answers_windows_and_masks_match_recorded_python_results() {
    let fixture = fixture!("redact");
    for case in cases(&fixture, "answers") {
        match parse_json(text(&case["text"])) {
            Ok(value) => assert_eq!(one_line(&value, true), case["value"], "{case}"),
            Err(Fail::Py("_InvalidReply", _)) => assert_eq!(case["error"], "_InvalidReply"),
            Err(Fail::Py(kind, message)) => {
                assert_eq!(format!("{kind}: {message}"), case["error"], "{case}");
            }
            Err(error) => panic!("{case}: {error:?}"),
        }
    }
    for case in cases(&fixture, "windows") {
        let size = usize::try_from(case["size"].as_u64().unwrap()).unwrap();
        let windows = text_windows(&steps(case).unwrap(), size).unwrap();
        assert_eq!(json!(windows), case["windows"], "{case}");
    }
    for case in cases(&fixture, "masks") {
        let identifiers = case["identifiers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| Identifier {
                value: text(&item["value"]).to_owned(),
                kind: text(&item["type"]).to_owned(),
            });
        let identifiers: Vec<Identifier> = identifiers.collect();
        match steps(case).and_then(|steps| apply_identifiers(&steps, &identifiers)) {
            Ok((out, applied)) => {
                assert_eq!(json!(applied), case["applied"], "{case}");
                let expected = Py::from(&case["out"]);
                assert_eq!(one_line(&Py::List(out), false), one_line(&expected, false));
            }
            Err(Fail::Py(kind, _)) => assert_eq!(kind, case["error"], "{case}"),
            Err(error) => panic!("{case}: {error:?}"),
        }
    }
}

#[tokio::test]
async fn the_gate_matches_recorded_python_verdicts() {
    let fixture = fixture!("redact");
    for case in cases(&fixture, "gate") {
        let script = Script::new(&Py::from(&case["calls"])).unwrap();
        let limits = Limits {
            window: case["window"].as_i64().unwrap(),
            workers: 1,
        };
        let given = Py::from(&case["trajectory"]);
        let (redacted, verdict) = redact_trajectory(&given, &limits, &script).await;
        assert_eq!(verdict, case["verdict"], "{case}");
        let expected = if case["redacted"].is_null() {
            given
        } else {
            Py::from(&case["redacted"])
        };
        assert_eq!(
            one_line(&redacted, false),
            one_line(&expected, false),
            "{case}"
        );
        assert!(script.is_finished(), "{case}");
    }
}

/// The API key belongs to one server. Python would send it to the next one.
#[tokio::test]
async fn a_redirect_to_another_server_loses_the_api_key() {
    let other = serve(&json!([{"body": "{\"results\": []}"}])).await;
    let first = serve(&json!([{"status": 302, "location": format!("{}/x", other.base)}])).await;
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let env = [
        ("POSTHOG_CLI_API_KEY", "personal"),
        ("POSTHOG_CLI_PROJECT_ID", "7"),
        ("POSTHOG_HOST", &first.base),
    ];
    let mut console = Console {
        out: &mut out,
        err: &mut err,
        env: env.map(|(name, value)| (name.into(), value.into())).into(),
    };
    assert_eq!(export::run(&[], &mut console).await.unwrap(), 0);
    let key = |server: &Server| server.requests.lock().unwrap()[0]["authorization"].clone();
    assert_eq!(key(&first), "Bearer personal");
    assert_eq!(key(&other), Value::Null);
}
