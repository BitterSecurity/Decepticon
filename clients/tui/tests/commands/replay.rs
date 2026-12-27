//! Replays the scenarios recorded from the original in
//! `tests/golden/commands.json`.

use std::path::Path;
use std::rc::Rc;

use axum::body::Body;
use axum::response::Response;
use decepticon_tui::env::Env;
use decepticon_tui::host::Host;
use serde_json::{Value, json};

use crate::common::{Seen, Server};
use crate::screen::{Screen, run};

fn answer(routes: &Value, request: &Seen) -> Response {
    let route = &routes[format!("{} {}", request.method, request.url)];
    let (status, body) = match route["status"].as_u64() {
        Some(status) => (status as u16, route["body"].as_str().expect("body")),
        None => (404, "{}"),
    };
    let mut response = Response::builder()
        .status(status)
        .header("content-type", "application/json");
    if let Some(location) = route["location"].as_str() {
        response = response.header("location", location);
    }
    response
        .body(Body::from(body.to_owned()))
        .expect("response")
}

struct Replay {
    server: Server,
    root: tempfile::TempDir,
}

impl Replay {
    async fn new(scenario: &Value) -> Self {
        let root = tempfile::tempdir().expect("directory");
        for (name, text) in scenario["files"].as_object().into_iter().flatten() {
            let path = root.path().join(name);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("directories");
            std::fs::write(path, text.as_str().expect("text")).expect("file");
        }
        let routes = scenario["routes"].clone();
        let server = Server::start(move |request| answer(&routes, request)).await;
        Self { server, root }
    }

    fn fill(&self, text: &str) -> String {
        text.replace("$ROOT", &self.root.path().to_string_lossy())
            .replace("$URL", &self.server.url)
    }

    fn hide(&self, text: &str) -> String {
        text.replace(&*self.root.path().to_string_lossy(), "$ROOT")
            .replace(&self.server.url, "$URL")
    }

    fn hide_value(&self, value: &Value) -> Value {
        serde_json::from_str(&self.hide(&value.to_string())).expect("JSON")
    }

    fn host(&self, scenario: &Value) -> Rc<Host> {
        let bin = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/bin");
        let env = Env::from_pairs([
            ("PATH", format!("{}:/usr/bin:/bin", bin.display())),
            ("HOME", self.fill("$ROOT")),
            ("FAKE_LOG", self.fill("$ROOT/programs.log")),
        ]);
        for (name, value) in scenario["env"].as_object().expect("env") {
            env.set(name, self.fill(value.as_str().expect("value")));
        }
        Host::new(env).expect("host")
    }

    fn result(&self, screen: &Screen) -> Value {
        let log = std::fs::read_to_string(self.root.path().join("programs.log"));
        let programs: Vec<String> = log
            .unwrap_or_default()
            .lines()
            .map(|line| self.hide(line))
            .collect();
        let request = |seen: &Seen| {
            let body = if seen.body.is_empty() {
                String::new()
            } else {
                format!(" {}", seen.body)
            };
            format!("{} {}{body}", seen.method, seen.url)
        };
        let requests: Vec<String> = self.server.requests().iter().map(request).collect();
        json!({
            "calls": self.hide_value(&Value::Array(screen.calls.borrow().clone())),
            "requests": requests,
            "programs": programs,
            "assistant": screen.host.assistant_override(),
            "model": screen.host.model_override(),
        })
    }
}

async fn replay(scenario: &Value) -> Value {
    let replay = Replay::new(scenario).await;
    let mut screen = Screen::new(replay.host(scenario));
    screen.has_picker = scenario["noPicker"] != true;
    screen.accepts = scenario["refuse"] != true;
    let screen = Rc::new(screen);
    for step in scenario["steps"].as_array().expect("steps") {
        match step["pick"].as_str() {
            Some(value) => {
                screen.call(json!(["step", value]));
                let select = screen
                    .picker
                    .borrow()
                    .as_ref()
                    .expect("picker")
                    .on_select
                    .clone();
                select(value.into()).await.expect("selection");
            }
            None => {
                screen.call(json!(["step", step]));
                run(&screen, &replay.fill(step.as_str().expect("step"))).await;
            }
        }
    }
    replay.result(&screen)
}

/// Requests sent at the same time may arrive in either order.
fn sorted(mut result: Value) -> Value {
    if let Some(requests) = result["requests"].as_array_mut() {
        requests.sort_by_key(Value::to_string);
    }
    result
}

#[tokio::test]
async fn commands_behave_like_the_original() {
    let golden: Vec<Value> =
        serde_json::from_str(include_str!("../golden/commands.json")).expect("golden");
    assert!(golden.len() > 40);
    let mut different = Vec::new();
    for scenario in golden {
        let expected = sorted(scenario["result"].clone());
        let actual = sorted(replay(&scenario).await);
        for part in ["calls", "requests", "programs", "assistant", "model"] {
            if actual[part] != expected[part] {
                let show =
                    |value: &Value| serde_json::to_string_pretty(&value[part]).expect("JSON");
                let changes = similar::TextDiff::from_lines(&show(&expected), &show(&actual))
                    .unified_diff()
                    .to_string();
                different.push(format!("{} {part}\n{changes}", scenario["name"]));
            }
        }
    }
    assert!(different.is_empty(), "{}", different.join("\n"));
}
