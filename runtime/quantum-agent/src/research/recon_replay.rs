//! Replays recon tool calls that `test_rust_recon_parity.py` recorded.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Utc};
use quantum_agent_harness::backends::Fut;
use quantum_agent_harness::prelude::{Fail, ToolRef};
use serde_json::{Map, Value, json};

use super::probe_host::{HttpError, HttpRequest, HttpResponse, ProbeBody, ProbeCall, ProbeHost};
use crate::python_tool::{parity, pretty};
use crate::references::poc::lookup_poc;

/// A machine whose HTTP, DNS, ports, environment and clock come from one case.
pub(crate) struct RecordedHost {
    case: Value,
    workspace: String,
    requests: Mutex<Vec<Value>>,
}

impl RecordedHost {
    pub(crate) fn new(case: &Value, workspace: &Path) -> Arc<Self> {
        Arc::new(Self {
            case: case.clone(),
            workspace: workspace.to_str().unwrap().into(),
            requests: Mutex::default(),
        })
    }

    pub(crate) fn sent(&self) -> Value {
        let mut requests = std::mem::take(&mut *self.requests.lock().unwrap());
        requests.sort_by_key(|request| (request["url"].to_string(), request["method"].to_string()));
        json!(requests)
    }

    fn lists(&self, key: &str, item: &Value) -> bool {
        self.case[key]
            .as_array()
            .is_some_and(|items| items.contains(item))
    }
}

fn answer(recorded: &Value, url: String) -> Result<HttpResponse, HttpError> {
    let text = |key: &str| recorded[key].as_str().unwrap_or("").to_owned();
    if recorded.is_null() || recorded.get("error").is_some() {
        let (kind, message) = match text("error").as_str() {
            "ReadTimeout" => ("ReadTimeout", text("message")),
            "UnsupportedProtocol" => ("UnsupportedProtocol", text("message")),
            _ => ("ConnectError", "All connection attempts failed".into()),
        };
        return Err(HttpError { kind, message });
    }
    let body = match recorded.get("body_latin1") {
        Some(body) => body.as_str().unwrap().chars().map(|ch| ch as u8).collect(),
        None => match &recorded["body"] {
            Value::String(body) => body.clone().into_bytes(),
            Value::Null => Vec::new(),
            other => other.to_string().into_bytes(),
        },
    };
    let pad = match &recorded["pad"] {
        Value::Array(pad) => pad[0]
            .as_str()
            .unwrap()
            .repeat(pad[1].as_u64().unwrap() as usize),
        _ => String::new(),
    };
    let body = [pad.into_bytes(), body].concat();
    let headers = recorded["headers"]
        .as_object()
        .map_or_else(Vec::new, |map| {
            map.iter()
                .map(|(name, value)| (name.to_lowercase(), value.as_str().unwrap().into()))
                .collect()
        });
    Ok(HttpResponse {
        status: recorded["status"].as_u64().unwrap_or(200) as u16,
        url,
        headers,
        body,
    })
}

impl ProbeHost for RecordedHost {
    fn env(&self, name: &str) -> Option<String> {
        self.case["env"][name]
            .as_str()
            .map(|value| value.replace("<workspace>", &self.workspace))
    }

    fn now(&self) -> DateTime<Utc> {
        "2026-01-02T03:04:05Z".parse().unwrap()
    }

    fn http(&self, request: HttpRequest) -> Fut<'_, Result<HttpResponse, HttpError>> {
        let headers: BTreeMap<_, _> = request.headers.iter().cloned().collect();
        self.requests.lock().unwrap().push(json!({
            "method": request.method,
            "url": request.url,
            "headers": headers,
            "follow_redirects": request.follow_redirects,
            "connect_timeout": request.connect_timeout,
            "read_timeout": request.read_timeout,
        }));
        let recorded = &self.case["http"][format!("{} {}", request.method, request.url)];
        Box::pin(async move { answer(recorded, request.url) })
    }

    fn dig_cname<'a>(&'a self, name: &'a str) -> Fut<'a, Option<String>> {
        let output = match self.case["dig"].get(name) {
            Some(output) => output.as_str().map(str::to_owned),
            None => Some(String::new()),
        };
        Box::pin(async move { output })
    }

    fn full_name<'a>(&'a self, name: &'a str) -> Fut<'a, String> {
        let full = self.case["full_names"][name].as_str().unwrap_or(name);
        Box::pin(async move { full.to_owned() })
    }

    fn resolves<'a>(&'a self, name: &'a str) -> Fut<'a, bool> {
        Box::pin(async move { self.lists("resolves", &json!(name)) })
    }

    fn connects<'a>(&'a self, _name: &'a str, port: u16, _seconds: f64) -> Fut<'a, bool> {
        Box::pin(async move { self.lists("open_ports", &json!(port)) })
    }

    fn fetch_cve<'a>(&'a self, cve_id: &'a str) -> Fut<'a, Result<(), String>> {
        self.requests
            .lock()
            .unwrap()
            .push(json!({"method": "cve", "url": cve_id}));
        Box::pin(async { Err("offline".into()) })
    }

    fn exploit_urls(&self, cve_id: &str) -> Vec<String> {
        lookup_poc(cve_id, Some(&Path::new(&self.workspace).join("references")))
    }
}

pub(crate) fn write_files(root: &Path, files: &Value) {
    for (name, text) in files.as_object().into_iter().flatten() {
        let path = root.join(name);
        match text.as_str() {
            Some(text) => {
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, text).unwrap();
            }
            None => std::fs::remove_file(path).unwrap(),
        }
    }
}

fn git(root: &Path, args: &[&str]) {
    let identity = ["-c", "user.name=t", "-c", "user.email=t@example.com"];
    let output = Command::new("git")
        .args(identity)
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(root)
        .output()
        .unwrap();
    assert!(output.status.success(), "{args:?}: {output:?}");
}

/// Commits `base` on `main` and `head` on a branch that is checked out.
fn write_history(root: &Path, history: &Value) {
    if history.is_null() {
        return;
    }
    git(root, &["init", "-q", "-b", "main"]);
    write_files(root, &history["base"]);
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", "base"]);
    git(root, &["checkout", "-q", "-b", "change"]);
    write_files(root, &history["head"]);
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "--allow-empty", "-m", "head"]);
}

/// Python lists `suggested_tests` from an unordered set.
fn sort_sets(value: &mut Value) {
    match value {
        Value::Object(map) => {
            for (key, item) in map.iter_mut() {
                sort_sets(item);
                if key == "suggested_tests"
                    && let Some(items) = item.as_array_mut()
                {
                    items.sort_by_key(ToString::to_string);
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(sort_sets),
        _ => {}
    }
}

/// The reply as text, so that key order counts, or the kind of error raised.
pub(crate) fn outcome(result: Result<String, Fail>) -> String {
    match result {
        Ok(text) => {
            let mut value: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(pretty(&value), text, "not printed as Python prints it");
            sort_sets(&mut value);
            pretty(&value)
        }
        Err(Fail::Py(kind, _)) => format!("raises {kind}"),
        Err(other) => panic!("{other:?}"),
    }
}

pub(crate) fn expected(case: &Value) -> String {
    match case["expected"].get("raises") {
        Some(kind) => format!("raises {}", kind.as_str().unwrap()),
        None => pretty(&case["expected"]["output"]),
    }
}

/// Reads recorded calls. Fake tokens that a secret scanner takes for real ones
/// are placeholders in the files; `test_rust_recon_parity.py` has the same list.
fn load(fixture: &str) -> Value {
    let stripe = format!("sk_{}_{}", "test", "4e".repeat(12));
    let digitalocean = format!("dop_{}_{}", "v1", "d0".repeat(32));
    let text = fixture
        .replace("<fake-stripe-test-key>", &stripe)
        .replace("<fake-digitalocean-token>", &digitalocean);
    serde_json::from_str(&text).unwrap()
}

/// Checks the specs and replays every recorded call of `tools`.
pub(crate) async fn assert_tools_match(fixture: &str, tools: &[ToolRef], body: ProbeBody) {
    let recorded = load(fixture);
    parity::assert_specs_match(&recorded, tools);
    let cases = recorded["cases"].as_array().unwrap();
    for tool in tools.iter().map(|tool| tool.name()) {
        assert!(
            cases.iter().any(|case| case["tool"] == tool),
            "no recorded case for {tool}"
        );
    }
    for case in cases {
        let label = format!("{}: {}", case["tool"], case["name"]);
        let root = tempfile::tempdir().unwrap();
        write_files(root.path(), &case["files"]);
        write_history(root.path(), &case["git"]);
        let host = RecordedHost::new(case, root.path());
        let call = ProbeCall {
            host: host.clone(),
            workspace: Some(root.path().into()),
        };
        let args: &Map<String, Value> = case["args"].as_object().unwrap();
        let result = body(case["tool"].as_str().unwrap(), &call, args).await;
        assert_eq!(outcome(result), expected(case), "{label}");
        let sent = case.get("requests").cloned().unwrap_or(json!([]));
        assert_eq!(host.sent(), sent, "requests of {label}");
    }
}

/// Runs `check` on the arguments and result of each recorded `unit` call.
pub(crate) fn each_unit(fixture: &str, unit: &str, check: impl Fn(&[Value], &Value)) {
    let recorded = load(fixture);
    let calls = recorded["units"][unit].as_array().unwrap();
    assert!(!calls.is_empty());
    for call in calls {
        check(call["args"].as_array().unwrap(), &call["expected"]);
    }
}
