use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::body::Body;
use axum::http::Request;
use regex::Regex;
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;

use super::app::{App, router};
use super::kernel::{Kernel, Target};
use super::reaper::Reaper;
use super::tmux::Timing;
use super::workspace::tmux_name;

mod client;
mod sessions;
mod units;
mod wire;

const TOKEN: &str = "synthetic-token";
/// Last part of the workspace that the fixture was recorded in.
const NAME: &str = "port-live-7c1d";

fn fixture() -> Value {
    let raw = include_str!("../../fixtures/parity-units/sandbox_server.json");
    serde_json::from_str(raw).unwrap()
}

/// A daemon with its own `/workspace` and a folder outside it.
struct Daemon {
    app: Arc<App>,
    /// Ends the sessions, also when the test fails; so it goes before `folder`.
    _reaper: Reaper,
    folder: TempDir,
}

impl Daemon {
    fn new(token: Option<&str>, timing: Timing) -> Self {
        let folder = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(folder.path().join("root").join(NAME)).unwrap();
        std::fs::create_dir(folder.path().join("out")).unwrap();
        let environment: BTreeMap<_, _> = [
            ("DECEPTICON_X", "a'b c"),
            ("HTTPS_PROXY", "http://127.0.0.1:1"),
            ("OTHER_VAR", "other"),
        ]
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .into();
        let root = folder.path().join("root");
        let workspace = root.join(NAME);
        let kernel = Kernel::with_root(
            root.to_str().unwrap(),
            workspace.to_str().unwrap(),
            20,
            &environment,
            timing,
        );
        let app = Arc::new(App {
            kernel,
            token: token.map(|token| token.as_bytes().to_vec()),
            managed: false,
        });
        let sockets = ["", "/sub"].map(|below| {
            let workspace = format!("{}{below}", workspace.display());
            tmux_name(root.to_str().unwrap(), "main", &workspace)
                .trim_end_matches("main")
                .to_owned()
        });
        Self {
            app,
            _reaper: Reaper::new(folder.path(), &sockets),
            folder,
        }
    }

    fn root(&self) -> PathBuf {
        self.folder.path().join("root")
    }

    fn workspace(&self) -> PathBuf {
        self.root().join(NAME)
    }

    fn outside(&self) -> PathBuf {
        self.folder.path().join("out")
    }

    async fn send(&self, request: Request<Body>) -> (u16, String, String) {
        let response = router(self.app.clone()).oneshot(request).await.unwrap();
        let kind = response.headers()["content-type"].to_str().unwrap().into();
        let status = response.status().as_u16();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX);
        let body = String::from_utf8(body.await.unwrap().to_vec()).unwrap();
        (status, kind, body)
    }

    async fn post(&self, path: &str, body: &Value) -> (u16, Value) {
        let request = Request::post(path)
            .header("authorization", format!("Bearer {TOKEN}"))
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let (status, _, body) = self.send(request).await;
        (status, serde_json::from_str(&body).unwrap_or(json!(body)))
    }

    async fn output(&self, path: &str, body: &Value) -> String {
        let (status, reply) = self.post(path, body).await;
        assert_eq!(status, 200, "{reply}");
        reply["output"].as_str().unwrap().to_owned()
    }
}

fn target<'a>(session: &'a str) -> Target<'a> {
    Target {
        session,
        workspace: None,
    }
}

fn has_tmux() -> bool {
    let found = std::process::Command::new("tmux").arg("-V").output();
    if found.is_err() {
        eprintln!("skipped: tmux is not installed");
    }
    found.is_ok()
}

fn is_running(pid: &str) -> bool {
    super::managed::process_identity(pid.trim().parse().unwrap()).is_some()
}

/// Fails a test that hangs, so that its cleanup still runs.
async fn limited(test: impl Future<Output = ()>) {
    let limit = std::time::Duration::from_secs(120);
    let done = tokio::time::timeout(limit, test).await;
    done.expect("the test took too long");
}

/// Polls for up to five seconds.
async fn eventually(check: impl Fn() -> bool) -> bool {
    for _ in 0..100 {
        if check() {
            return true;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    false
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}
