use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Request as HttpRequest, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use regex::Regex;
use serde_json::{Value, json};
use tempfile::TempDir;

use super::*;
use crate::sandbox_server::reaper::Reaper;

fn fixture() -> Vec<Value> {
    let raw = include_str!("../../fixtures/parity-units/sandbox_browser.json");
    let fixture: Value = serde_json::from_str(raw).unwrap();
    fixture["cases"].as_array().unwrap().clone()
}

struct FakeState {
    folder: PathBuf,
    token: String,
}

fn append(path: &Path, line: &Value) {
    let mut lines = std::fs::read_to_string(path).unwrap_or_default();
    lines.push_str(&format!("{line}\n"));
    std::fs::write(path, lines).unwrap();
}

/// Notes the call and gives the answer that the test has prepared for it.
async fn fake_answer(State(fake): State<Arc<FakeState>>, request: HttpRequest) -> Response {
    let (parts, body) = request.into_parts();
    let body = axum::body::to_bytes(body, usize::MAX).await.unwrap();
    let mut body: Value = serde_json::from_slice(&body).unwrap();
    // How often the runner asked before the browser was up varies.
    assert!(body.as_object_mut().unwrap().remove("id").unwrap().is_u64());
    let header = |name: &str| parts.headers[name].to_str().unwrap().to_owned();
    let call = json!({
        "path": parts.uri.path(),
        "auth": header("authorization") == format!("Bearer {}", fake.token),
        "accept": header("accept"),
        "body": body,
    });
    append(&fake.folder.join("calls.jsonl"), &call);
    let replies = std::fs::read(fake.folder.join("replies.json")).unwrap();
    let replies: Value = serde_json::from_slice(&replies).unwrap();
    let name = body["params"]["name"].as_str().or(body["method"].as_str());
    let default = json!({"result": {}});
    let reply = replies.get(name.unwrap()).unwrap_or(&default);
    let status = reply["status"].as_u64().unwrap_or(200);
    let status = StatusCode::from_u16(u16::try_from(status).unwrap()).unwrap();
    if let Some(location) = reply["location"].as_str() {
        return (status, [("location", location.to_owned())]).into_response();
    }
    let text = reply["raw"].as_str().map(str::to_owned);
    (status, text.unwrap_or_else(|| reply.to_string())).into_response()
}

/// Not a test: `fake_binary` runs this as the browser's process.
#[tokio::test]
#[ignore = "helper process of the other tests"]
async fn fake_browser() {
    let Ok(port) = std::env::var("FAKE_BROWSER_PORT") else {
        return;
    };
    let folder = std::env::current_dir().unwrap().join("../../fake");
    let variable = |name: &str| std::env::var(name).unwrap();
    let token = variable("OBSCURA_MCP_TOKEN");
    let own = rustix::process::getpid();
    let args: Vec<_> = std::env::var("FAKE_BROWSER_ARGS")
        .unwrap()
        .split_whitespace()
        .map(str::to_owned)
        .collect();
    let start = json!({
        "args": args,
        "private": variable("OBSCURA_ALLOW_PRIVATE_NETWORK"),
        "storage": variable("OBSCURA_STORAGE_DIR"),
        "token": token.len(),
        "leader": rustix::process::getsid(None).unwrap() == own,
    });
    append(&folder.join("starts.jsonl"), &start);
    let address = format!("127.0.0.1:{port}");
    let listener = tokio::net::TcpListener::bind(address).await.unwrap();
    let app = axum::Router::new()
        .fallback(fake_answer)
        .with_state(Arc::new(FakeState { folder, token }));
    axum::serve(listener, app).await.unwrap();
}

/// Its reaper ends the browser, also when a test fails, before the folder goes.
struct Sandbox {
    _reaper: Reaper,
    folder: TempDir,
}

impl Sandbox {
    fn new() -> Self {
        let folder = tempfile::tempdir().unwrap();
        let sandbox = Self {
            _reaper: Reaper::new(folder.path(), &[]),
            folder,
        };
        std::fs::create_dir(sandbox.path().join("fake")).unwrap();
        sandbox.reply(&json!({}));
        let test = std::env::current_exe().unwrap();
        // This program starts itself again as the browser, unless told to exit.
        let script = format!(
            concat!(
                "#!/bin/sh\n",
                "[ \"$1 $2 $3 $4 $5\" = 'mcp --http --host 127.0.0.1 --port' ] || exit 9\n",
                "export FAKE_BROWSER_PORT=\"$6\"; shift 6; export FAKE_BROWSER_ARGS=\"$*\"\n",
                "[ -e ../../fake/exit ] && exit 3\n",
                "[ -e ../../fake/mute ] && exec sleep 60\n",
                "exec '{}' --ignored --exact sandbox_browser::tests::fake_browser --nocapture\n",
            ),
            test.display()
        );
        let binary = sandbox.binary();
        std::fs::write(&binary, script).unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
        sandbox
    }

    fn path(&self) -> &Path {
        self.folder.path()
    }

    fn binary(&self) -> PathBuf {
        self.path().join("fake/obscura")
    }

    fn reply(&self, replies: &Value) {
        std::fs::write(self.path().join("fake/replies.json"), replies.to_string()).unwrap();
    }

    fn browser(&self) -> Obscura {
        let mut browser = Obscura::new(self.path());
        browser.binary = Some(self.binary());
        browser.proxy = None;
        browser
    }

    fn masked(&self, text: &str) -> String {
        let text = text.replace(self.path().to_str().unwrap(), "{ws}");
        let stamp = Regex::new(r"\d{8}T\d{6}Z").unwrap();
        stamp.replace_all(&text, "{stamp}").into_owned()
    }

    /// Takes the lines that the fake browser has noted.
    fn noted(&self, name: &str) -> Value {
        let path = self.path().join("fake").join(name);
        let Ok(lines) = std::fs::read_to_string(&path) else {
            return json!([]);
        };
        std::fs::remove_file(path).unwrap();
        let lines = self.masked(&lines);
        let lines = lines
            .lines()
            .map(|line| serde_json::from_str(line).unwrap());
        Value::Array(lines.collect())
    }

    fn state(&self) -> Value {
        let state = std::fs::read(self.path().join(".browser/obscura/server.json"));
        serde_json::from_slice(&state.unwrap()).unwrap()
    }

    async fn ask(&self, raw: &[u8], browser: &mut Obscura) -> Result<String, Fault> {
        let mut action = "shutdown".to_owned();
        let outcome = match Request::parse(raw) {
            Ok(request) => {
                action.clone_from(&request.action);
                browser.invoke(&request).await
            }
            Err(error) => Err(error),
        };
        match outcome {
            Ok(outcome) => Ok(outcome.to_json(&action, PROVIDER)),
            Err(Fault::Coded(code, text)) => Ok(failure(&action, PROVIDER, code, &text)),
            Err(error) => Err(error),
        }
    }

    async fn replay(&self, case: &Value) {
        self.reply(&case["replies"]);
        if case["replies"].get("exit").is_some() {
            std::fs::write(self.path().join("fake/exit"), "").unwrap();
        }
        let mut browser = self.browser();
        let starts = case["replies"].get("exit").or(case.get("proxy"));
        if case["nobin"] == true || starts.is_some() {
            browser.shutdown().await.unwrap();
        }
        if case["nobin"] == true {
            browser.binary = Some("/nonexistent".into());
        }
        browser.proxy = case["proxy"].as_str().map(str::to_owned);
        let raw = case["raw"].as_str().map_or_else(
            || case["request"].to_string().into_bytes(),
            |raw| raw.as_bytes().to_vec(),
        );
        match self.ask(&raw, &mut browser).await {
            Ok(line) => assert_eq!(json!(self.masked(&line) + "\n"), case["stdout"]),
            Err(_) => assert_eq!((&case["stdout"], &case["code"]), (&json!(""), &json!(1))),
        }
        if case["replies"].get("exit").is_none() {
            assert_eq!(self.noted("starts.jsonl"), case["starts"], "{case}");
        }
        assert_eq!(self.noted("calls.jsonl"), case["calls"], "{case}");
        std::fs::remove_file(self.path().join("fake/exit")).ok();
    }

    /// Paths and modes of everything the runner has written.
    fn files(&self) -> Vec<Value> {
        let mut found = Vec::new();
        let mut folders = vec![self.path().to_owned()];
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                if path.ends_with("fake") {
                    continue;
                }
                let info = path.symlink_metadata().unwrap();
                let mode = format!("0o{:o}", info.permissions().mode());
                found.push(json!([self.masked(path.to_str().unwrap()), mode]));
                if info.is_dir() {
                    folders.push(path);
                }
            }
        }
        found.sort_by_key(|file| file[0].as_str().unwrap().to_owned());
        found
    }
}

#[tokio::test]
async fn actions_match_recorded_python_runs() {
    let sandbox = Sandbox::new();
    for case in fixture() {
        if case.get("request").is_some() || case.get("raw").is_some() {
            sandbox.replay(&case).await;
        }
        if let Some(files) = case["files"].as_array() {
            sandbox.browser().shutdown().await.unwrap();
            let mut expected = files.clone();
            // The recording's own link, which these cases do not use.
            expected.retain(|file| file[0] != "{ws}/esc");
            assert_eq!(sandbox.files(), expected);
        }
    }
}

#[tokio::test]
async fn command_lines_match_recorded_python_runs() {
    for case in fixture() {
        let Some(cli) = case["cli"].as_array() else {
            continue;
        };
        let workspace = "/workspace/port-browser-91e";
        let args: Vec<_> = cli
            .iter()
            .map(|arg| arg.as_str().unwrap().replace("{ws}", workspace))
            .collect();
        let (stdout, code) = match run(&args, br#"{"action": "snapshot"}"#.as_slice()).await {
            Ok((line, ok)) => (line + "\n", u8::from(!ok)),
            Err(RunError::Usage(_)) => (String::new(), 2),
            Err(RunError::Crash(_)) => (String::new(), 1),
        };
        assert_eq!(json!(stdout), case["stdout"], "{args:?}");
        assert_eq!(json!(code), case["code"], "{args:?}");
    }
}

#[test]
fn a_link_out_of_the_workspace_is_resolved_before_the_check() {
    let folder = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink("/etc", folder.path().join("link")).unwrap();
    let link = folder.path().join("link");
    assert!(resolve_workspace(link.to_str().unwrap()).is_err());
    assert!(resolve_workspace("/workspace/../etc").is_err());
    assert_eq!(
        resolve_workspace("/workspace/a/../b").unwrap(),
        Path::new("/workspace/b")
    );
}

#[test]
fn an_oversized_request_is_refused() {
    let request = |length: usize| {
        let text = json!({"action": "snapshot", "args": {"x": ""}}).to_string();
        text.replace("\"\"", &format!("\"{}\"", "a".repeat(length - text.len())))
    };
    assert!(Request::parse(request(MAX_REQUEST_BYTES).as_bytes()).is_ok());
    let large = request(MAX_REQUEST_BYTES + 1);
    let refused = Request::parse(large.as_bytes()).err();
    assert_eq!(refused, Some(invalid_request("request too large")));
    let endless = read_request(Source::Stdin, std::io::repeat(b' ')).err();
    assert_eq!(endless, Some(invalid_request("request too large")));
}

#[tokio::test]
async fn the_token_does_not_follow_a_redirect() {
    let sandbox = Sandbox::new();
    let replies = json!({"browser_back": {"status": 307, "location": "/elsewhere"}});
    sandbox.reply(&replies);
    let mut browser = sandbox.browser();
    let line = sandbox.ask(br#"{"action": "back"}"#, &mut browser).await;
    assert!(line.unwrap().contains("HTTP Error 307"));
    let calls = sandbox.noted("calls.jsonl");
    assert!(
        calls
            .as_array()
            .unwrap()
            .iter()
            .all(|call| call["path"] == "/mcp")
    );
    browser.shutdown().await.unwrap();
}

fn runs(state: &Value) -> bool {
    let pid = u32::try_from(state["pid"].as_u64().unwrap()).unwrap();
    crate::sandbox_server::managed::process_identity(pid).is_some()
}

#[tokio::test]
async fn a_browser_is_private_and_ends_with_shutdown() {
    let sandbox = Sandbox::new();
    let mut browser = sandbox.browser();
    let back = br#"{"action": "back"}"#;
    sandbox.ask(back, &mut browser).await.unwrap();
    let first = sandbox.state();
    let file = sandbox.path().join(".browser/obscura/server.json");
    let mode = file.metadata().unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    // An unhealthy browser is ended and replaced.
    sandbox.reply(&json!({"tools/list": {"status": 500}}));
    sandbox.ask(back, &mut browser).await.unwrap();
    let second = sandbox.state();
    assert_ne!(first["pid"], second["pid"]);
    assert_ne!(first["token"], second["token"]);
    assert!(!runs(&first) && runs(&second));
    browser.shutdown().await.unwrap();
    assert!(!runs(&second));
    assert!(!file.exists());
}

#[tokio::test]
async fn a_browser_that_never_answers_is_stopped() {
    let sandbox = Sandbox::new();
    std::fs::write(sandbox.path().join("fake/mute"), "").unwrap();
    let mut browser = sandbox.browser();
    browser.start_timeout = Duration::from_secs(1);
    let line = sandbox.ask(br#"{"action": "back"}"#, &mut browser).await;
    assert!(line.unwrap().contains("obscura mcp did not start; see "));
    let folder = sandbox.path().join(".browser/obscura");
    assert!(!folder.join("server.json").exists());
    let left = std::fs::read_dir("/proc").unwrap().filter(|entry| {
        let cwd = entry.as_ref().unwrap().path().join("cwd");
        std::fs::read_link(cwd).is_ok_and(|cwd| cwd == folder)
    });
    assert_eq!(left.count(), 0);
}

#[tokio::test]
async fn a_browser_gets_no_other_open_files() {
    let sandbox = Sandbox::new();
    std::fs::write(sandbox.path().join("fake/mute"), "").unwrap();
    let (reader, writer) = std::io::pipe().unwrap();
    rustix::io::fcntl_setfd(&writer, rustix::io::FdFlags::empty()).unwrap();
    std::fs::create_dir_all(sandbox.path().join(".browser/obscura")).unwrap();
    let mut child = sandbox.browser().spawn(1, "synthetic").unwrap();
    // Until exec, the child has a copy too.
    std::thread::sleep(Duration::from_millis(300));
    drop(writer);
    let end = tokio::task::spawn_blocking(move || std::io::read_to_string(reader));
    let end = tokio::time::timeout(Duration::from_secs(5), end).await;
    child.kill().unwrap();
    child.wait().unwrap();
    assert_eq!(end.unwrap().unwrap().unwrap(), "");
}

#[tokio::test]
async fn a_recorded_process_group_number_is_never_signalled() {
    let sandbox = Sandbox::new();
    let folder = sandbox.path().join(".browser/obscura");
    std::fs::create_dir_all(&folder).unwrap();
    for pid in [json!(0), json!(-1), json!(true), json!("1"), Value::Null] {
        let state = json!({"pid": pid, "port": 1, "token": "x"});
        std::fs::write(folder.join("server.json"), state.to_string()).unwrap();
        sandbox.browser().shutdown().await.unwrap();
        assert!(!folder.join("server.json").exists());
    }
}
