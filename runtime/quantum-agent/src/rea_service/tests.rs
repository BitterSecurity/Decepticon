//! Replays the calls recorded from `containers/rea_service.py` with the same
//! stand-in for the REA process.

use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use regex::Regex;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

use super::{Failure, Settings, address, run};
use crate::python_tool::parity::read_fixture;

const RECORDED: &str = include_str!("../../fixtures/parity-units/rea_service.json");
const FAKE: &str = include_str!("../../fixtures/parity-units/fake_rea.py");

struct Place<'a> {
    root: &'a Path,
    host: String,
}

impl Place<'_> {
    fn mask(&self, text: &str) -> String {
        let root = self.root.to_str().unwrap();
        let text = text.replace(&format!("{root}/workspace"), "<workspace>");
        let text = text.replace(root, "<root>").replace(&self.host, "<host>");
        let run = Regex::new("run_[0-9a-f]{32}").unwrap();
        let text = run.replace_all(&text, "run_<id>");
        let staged = Regex::new(r"(decepticon-rea-(?:source|export)-)\w+").unwrap();
        staged.replace_all(&text, "${1}<id>").into_owned()
    }

    async fn send(&self, step: &Value) -> Value {
        for (name, text) in step["write"].as_object().into_iter().flatten() {
            let path = self.root.join("workspace").join(name);
            fs::write(path, text.as_str().unwrap()).unwrap();
        }
        let workspace = self.root.join("workspace");
        let body = match &step["body"] {
            Value::Null => String::new(),
            Value::String(text) => text.clone(),
            body => body
                .to_string()
                .replace("<workspace>", workspace.to_str().unwrap()),
        };
        let method = step["method"].as_str().unwrap().parse().unwrap();
        let url = format!("http://{}{}", self.host, step["path"].as_str().unwrap());
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let reply = client.request(method, url).body(body).send().await.unwrap();
        let mut headers = json!({});
        for name in ["content-type", "allow", "location"] {
            if let Some(value) = reply.headers().get(name) {
                headers[name] = self.mask(value.to_str().unwrap()).into();
            }
        }
        let status = reply.status().as_u16();
        let body = self.mask(&reply.text().await.unwrap());
        json!({"status": status, "headers": headers, "body": body})
    }

    fn files(&self, dir: &Path, found: &mut Vec<[String; 2]>) {
        for entry in fs::read_dir(dir).into_iter().flatten() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                self.files(&path, found);
            } else {
                let name = path.strip_prefix(self.root).unwrap().to_str().unwrap();
                let text = fs::read_to_string(&path).unwrap();
                found.push([self.mask(name), self.mask(&text)]);
            }
        }
    }

    fn log(&self) -> Vec<Value> {
        let log = fs::read_to_string(self.root.join("fake/log.jsonl")).unwrap();
        log.lines()
            .map(|line| serde_json::from_str(&self.mask(line)).unwrap())
            .collect()
    }
}

fn prepare(case: &Value, root: &Path) -> Settings {
    for name in ["workspace", "fake", "bin", "tmp"] {
        fs::create_dir(root.join(name)).unwrap();
    }
    for (name, text) in case["files"].as_object().unwrap() {
        fs::write(root.join("workspace").join(name), text.as_str().unwrap()).unwrap();
    }
    let scenario = case["scenario"].to_string();
    fs::write(root.join("fake/scenario.json"), scenario).unwrap();
    let node = root.join("bin/node");
    fs::write(&node, FAKE).unwrap();
    fs::set_permissions(&node, fs::Permissions::from_mode(0o755)).unwrap();
    let mut path = root.join("bin").into_os_string();
    path.push(":");
    path.push(std::env::var_os("PATH").unwrap());
    let workspace = root.join("workspace").into_os_string();
    let env: HashMap<OsString, OsString> = HashMap::from([
        ("PATH".into(), path),
        ("REA_WORKSPACE_ROOT".into(), workspace),
        ("REA_ENTRY_PATH".into(), "/opt/entry.mjs".into()),
        ("FAKE_REA".into(), root.join("fake").into_os_string()),
    ]);
    Settings::new(env, root.join("tmp"))
}

/// Pydantic's own text is not reproduced; the status is.
fn without_pydantic(step: &Value) -> Value {
    let mut step = step.clone();
    let body = step["body"].as_str().unwrap();
    if body.contains("errors.pydantic.dev") || body.contains("invalid MCP message") {
        step["body"] = "<validation error>".into();
    }
    step
}

async fn replay(case: &Value) {
    let name = &case["name"];
    let expected = &case["expected"];
    let dir = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let settings = prepare(case, &root);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let place = Place {
        root: &root,
        host: listener.local_addr().unwrap().to_string(),
    };
    let (stop, stopped) = oneshot::channel::<()>();
    let service = tokio::spawn(run(settings, listener, async {
        stopped.await.unwrap();
    }));
    if expected["started"] == false {
        let ended = service.await.unwrap();
        assert!(matches!(ended, Err(Failure::Startup(_))), "{name}");
    } else {
        for (index, step) in case["steps"].as_array().unwrap().iter().enumerate() {
            let actual = without_pydantic(&place.send(step).await);
            let expected = without_pydantic(&expected["steps"][index]);
            assert_eq!(actual, expected, "{name}: step {index}");
        }
        stop.send(()).unwrap();
        let ended = service.await.unwrap();
        // Python leaves its copy of the binary behind when it cannot stop cleanly.
        let clean = expected["left_in_tmp"] == 0;
        assert_eq!(ended.is_ok(), clean, "{name}: {ended:?}");
    }
    assert_eq!(json!(place.log()), expected["log"], "{name}");
    let mut after = Vec::new();
    place.files(&root.join("workspace/.analysis"), &mut after);
    after.sort();
    assert_eq!(json!(after), expected["after"], "{name}");
    assert_eq!(fs::read_dir(root.join("tmp")).unwrap().count(), 0, "{name}");
}

#[tokio::test]
async fn the_service_matches_the_recorded_one() {
    let recorded = read_fixture(RECORDED);
    let cases = recorded["cases"].as_array().unwrap();
    assert_eq!(cases.len(), 26);
    for case in cases {
        replay(case).await;
    }
}

#[tokio::test]
async fn a_caller_that_hangs_up_does_not_stop_a_call() {
    let recorded = read_fixture(RECORDED);
    let dir = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let settings = prepare(&recorded["cases"][1], &root);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let host = listener.local_addr().unwrap().to_string();
    let (stop, stopped) = oneshot::channel::<()>();
    let service = tokio::spawn(run(settings, listener, async {
        stopped.await.unwrap();
    }));
    let place = Place { root: &root, host };
    let body = json!({"binary_path": root.join("workspace/a.bin"), "name": "list_strings"});
    let step = json!({"method": "POST", "path": "/call", "body": body});
    let quick = std::time::Duration::from_millis(5);
    assert!(
        tokio::time::timeout(quick, place.send(&step))
            .await
            .is_err()
    );
    stop.send(()).unwrap();
    service.await.unwrap().unwrap();
    let log = place.log();
    let called = |name: &str| {
        log.iter()
            .filter(|line| line["params"]["name"] == name)
            .count()
    };
    assert!(called("list_strings") <= 1);
    assert_eq!(called("open_binary"), called("close_binary"));
}

#[test]
fn the_address_comes_from_the_options_of_uvicorn() {
    let read =
        |args: &[&str]| address(&args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>());
    assert_eq!(read(&[]).unwrap().to_string(), "0.0.0.0:8082");
    let given = read(&["--host", "127.0.0.1", "--port", "9"]);
    assert_eq!(given.unwrap().to_string(), "127.0.0.1:9");
    assert!(read(&["--port", "many"]).is_err());
    assert!(read(&["--reload"]).is_err());
}
