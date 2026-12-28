//! Compares scans with recorded runs of the Python command, on a loopback server.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::response::IntoResponse;
use decepticon_quantum_runtime::cli::Console;
use decepticon_quantum_runtime::cli::argparse::Stop;
use regex::Regex;
use serde_json::{Value, json};

use super::{PARSER, run};

const ARGUMENTS: &str = include_str!("../../../../fixtures/cli_scan_argument_cases.json");
const CASES: &str = include_str!("../../../../fixtures/cli_scan_cases.json");

fn strings(value: &Value) -> Vec<String> {
    let items = value.as_array().unwrap().iter();
    items
        .map(|item| item.as_str().unwrap().to_owned())
        .collect()
}

fn check_arguments(case: &Value) -> Result<(), String> {
    let args = strings(&case["args"]);
    let result = PARSER.parse(&args);
    let same = match (&result, case["values"].as_object()) {
        (Err(Stop::Help(help)), None) => case["code"] == 0 && case["stdout"] == *help,
        (Err(Stop::Usage(text)), None) => case["code"] == 2 && case["stderr"] == *text,
        (Ok(parsed), Some(expected)) => {
            let given = parsed.names().all(|name| expected.contains_key(name));
            given
                && expected.iter().all(|(name, value)| match value {
                    Value::Bool(set) => parsed.is_set(name) == *set,
                    Value::Array(_) => parsed.all(name) == strings(value),
                    text => parsed.get(name) == text.as_str(),
                })
        }
        _ => false,
    };
    same.then_some(())
        .ok_or(format!("{args:?} gave {result:?}, not {case}"))
}

#[test]
fn arguments_are_read_as_recorded() {
    let recorded: Value = serde_json::from_str(ARGUMENTS).unwrap();
    let cases = recorded["scan"].as_array().unwrap();
    assert!(cases.len() > 90);
    let wrong: Vec<_> = cases
        .iter()
        .filter_map(|case| check_arguments(case).err())
        .collect();
    assert!(
        wrong.is_empty(),
        "{} wrong:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

struct Server {
    case: Value,
    seen: Mutex<Vec<Value>>,
    keys: Mutex<Vec<Option<String>>>,
}

async fn answer(
    State(server): State<Arc<Server>>,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> impl IntoResponse {
    let key = headers.get("x-api-key");
    let key = key.map(|key| key.to_str().unwrap().to_owned());
    server.keys.lock().unwrap().push(key);
    let body: Value = serde_json::from_slice(&body).unwrap();
    let seen = json!({"path": uri.path(), "body": body});
    server.seen.lock().unwrap().push(seen);
    let delay = server.case["delay"].as_u64().unwrap();
    tokio::time::sleep(Duration::from_secs(delay)).await;
    let stream = uri.path().ends_with("/stream");
    let reply = &server.case[if stream { "run" } else { "thread" }];
    let status = u16::try_from(reply["status"].as_u64().unwrap()).unwrap();
    let kind = if stream && status == 200 {
        "text/event-stream"
    } else {
        "application/json"
    };
    (
        StatusCode::from_u16(status).unwrap(),
        [(header::CONTENT_TYPE, kind)],
        reply["body"].as_str().unwrap().to_owned(),
    )
}

async fn serve(case: &Value) -> (Arc<Server>, String) {
    let server = Arc::new(Server {
        case: case.clone(),
        seen: Mutex::default(),
        keys: Mutex::default(),
    });
    let app = Router::new().fallback(answer).with_state(server.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (server, url)
}

/// The files below `dir` with their modes and texts.
fn files(root: &Path, dir: &Path, found: &mut BTreeMap<String, Value>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files(root, &path, found);
            continue;
        }
        let name = path
            .strip_prefix(root)
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned();
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        let text = fs::read_to_string(&path).unwrap();
        found.insert(name, json!([format!("0o{mode:o}"), text]));
    }
}

fn place_files(case: &Value, root: &Path) {
    for (name, text) in case["files"].as_object().unwrap() {
        let path = root.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text.as_str().unwrap()).unwrap();
        fs::set_permissions(&path, PermissionsExt::from_mode(0o644)).unwrap();
    }
}

async fn replay(case: &Value) -> Value {
    let dir = tempfile::tempdir().unwrap();
    let root: PathBuf = fs::canonicalize(dir.path()).unwrap();
    let runtime_root = root.join("rt");
    fs::create_dir(&runtime_root).unwrap();
    place_files(case, &root);
    let (server, url) = serve(case).await;
    let place = |text: &str| {
        let text = text.replace("{root}", root.to_str().unwrap());
        text.replace("{url}", &url)
    };
    let mut args: Vec<_> = strings(&case["args"])
        .iter()
        .map(|arg| place(arg))
        .collect();
    if case["url"] == true {
        args.extend(["--langgraph-url".to_owned(), url.clone()]);
    }
    let env = case["env"].as_object().unwrap().iter();
    let env: HashMap<_, _> = env
        .map(|(name, value)| (name.clone(), place(value.as_str().unwrap())))
        .collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut console = Console {
        out: &mut out,
        err: &mut err,
        env,
    };
    let code = run(&args, &mut console, &runtime_root).await.unwrap();
    let mask = |text: Vec<u8>| {
        let text = String::from_utf8(text).unwrap();
        let text = text
            .replace(root.to_str().unwrap(), "{root}")
            .replace(&url, "{url}");
        let time = Regex::new(r"\d{4}-\d\d-\d\d \d\d:\d\d:\d\d,\d{3}").unwrap();
        time.replace_all(&text, "{time}").into_owned()
    };
    let mut after = BTreeMap::new();
    files(&runtime_root, &runtime_root, &mut after);
    let requests = Value::from(server.seen.lock().unwrap().clone()).to_string();
    let requests: Value = serde_json::from_str(&mask(requests.into_bytes())).unwrap();
    json!({
        "code": code,
        "stdout": mask(out),
        "stderr": mask(err),
        "requests": requests,
        "after": after,
    })
}

#[tokio::test]
async fn scans_match_the_recorded_runs() {
    let recorded: Value = serde_json::from_str(CASES).unwrap();
    let cases = recorded["cases"].as_array().unwrap();
    assert!(cases.len() >= 20);
    let mut wrong = Vec::new();
    for case in cases {
        let outcome = replay(case).await;
        for (field, actual) in outcome.as_object().unwrap() {
            if *actual != case[field] {
                wrong.push(format!(
                    "{}: {field} {actual}\n  not {}",
                    case["name"], case[field]
                ));
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "{} wrong:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

#[tokio::test]
async fn a_scan_sends_the_key_of_its_server() {
    let recorded: Value = serde_json::from_str(CASES).unwrap();
    let mut cases = recorded["cases"].as_array().unwrap().iter();
    let case = cases.find(|case| case["code"] == 0).unwrap();
    let (local, remote) = (
        "DECEPTICON_QUANTUM_API_TOKEN",
        "DECEPTICON_QUANTUM_REMOTE_API_TOKEN",
    );
    let env = HashMap::from([(local.to_owned(), "local"), (remote.to_owned(), "remote")]);
    let env = env.into_iter().map(|(name, key)| (name, key.to_owned()));
    let env: HashMap<_, _> = env.collect();
    for (name, key) in [("", "local"), ("me@", "remote")] {
        let (server, url) = serve(case).await;
        let url = url.replace("//", &format!("//{name}"));
        let mut console = Console {
            out: &mut Vec::new(),
            err: &mut Vec::new(),
            env: env.clone(),
        };
        let request = super::Request {
            url: &url,
            assistant: "decepticon",
            engagement: "acme",
            workspace: "/workspace/acme",
            scan_mode: "standard",
            targets: &[],
            instruction: "",
            events: false,
        };
        super::dispatch(&request, &mut console).await.unwrap();
        let expected = vec![Some(key.to_owned()); 2];
        assert_eq!(*server.keys.lock().unwrap(), expected);
    }
}

#[test]
fn an_unnamed_scan_is_named_after_its_start() {
    let name = super::default_name();
    let stamp = Regex::new(r"^scan-\d{8}-\d{6}$").unwrap();
    assert!(stamp.is_match(&name), "{name}");
}
