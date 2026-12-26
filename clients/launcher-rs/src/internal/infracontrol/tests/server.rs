use std::collections::BTreeSet;
use std::io::{Read as _, Write as _};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use tokio::sync::oneshot;

use super::super::server::{CleanupResponse, HealthResponse};
use super::super::{
    ALLOWLIST_EXTRA_ENV, Backend, Handle, Logger, Server, WorkloadState, WorkloadStatus,
    connect_unix, load_allowlist,
};
use super::golden;
use crate::internal::platform::go::{Context, Error, ErrorKind};
use crate::internal::platform::testenv::TestEnv;

#[derive(Default)]
pub struct FakeBackend {
    pub starts: AtomicUsize,
    pub stops: AtomicUsize,
    delay: Duration,
    running: Mutex<BTreeSet<String>>,
}

impl Backend for FakeBackend {
    fn start(&self, _: &Context, workload: &str, _: &str) -> Result<Handle, Error> {
        self.starts.fetch_add(1, Ordering::SeqCst);
        std::thread::sleep(self.delay);
        self.running.lock().unwrap().insert(workload.to_owned());
        Ok(running(workload))
    }

    fn stop(&self, _: &Context, workload: &str) -> Result<(), Error> {
        self.stops.fetch_add(1, Ordering::SeqCst);
        self.running.lock().unwrap().remove(workload);
        Ok(())
    }

    fn list(&self, _: &Context) -> Result<Vec<WorkloadStatus>, Error> {
        Ok(Vec::new())
    }

    fn name(&self) -> &str {
        "fake"
    }
}

fn running(workload: &str) -> Handle {
    Handle {
        workload: workload.to_owned(),
        state: WorkloadState::Running,
        engagement_id: String::new(),
    }
}

/// The backend the golden recording used.
struct Scripted;

impl Backend for Scripted {
    fn start(&self, _: &Context, workload: &str, _: &str) -> Result<Handle, Error> {
        if workload == "phishing" {
            return Err(Error::new("no"));
        }
        Ok(running(workload))
    }

    fn stop(&self, _: &Context, workload: &str) -> Result<(), Error> {
        if workload == "cloud" {
            return Err(Error::new("stop <failed> & \"quoted\""));
        }
        Ok(())
    }

    fn list(&self, _: &Context) -> Result<Vec<WorkloadStatus>, Error> {
        Ok(Vec::new())
    }

    fn name(&self) -> &str {
        "fake <&>"
    }
}

pub fn new_server(backend: Arc<dyn Backend>) -> Arc<Server> {
    let mut env = TestEnv::lock();
    env.set(ALLOWLIST_EXTRA_ENV, "");
    Server::new(backend, load_allowlist().unwrap(), Logger)
}

/// A daemon that listens on a socket of its own.
pub struct Daemon {
    dir: tempfile::TempDir,
    server: Arc<Server>,
    stop: Option<oneshot::Sender<()>>,
    thread: Option<JoinHandle<Result<(), Error>>>,
}

impl Daemon {
    pub fn start(backend: Arc<dyn Backend>) -> Self {
        Self::start_in(
            tempfile::Builder::new().prefix("ops-").tempdir().unwrap(),
            backend,
        )
    }

    pub fn start_in(dir: tempfile::TempDir, backend: Arc<dyn Backend>) -> Self {
        let server = new_server(backend);
        let (stop, stopped) = oneshot::channel::<()>();
        let (listening, path) = (Arc::clone(&server), dir.path().join("ops.sock"));
        let thread = std::thread::spawn(move || {
            tokio::runtime::Runtime::new().unwrap().block_on(async {
                let shutdown = async { drop(stopped.await) };
                listening.listen(shutdown, &path).await
            })
        });
        let daemon = Self {
            dir,
            server,
            stop: Some(stop),
            thread: Some(thread),
        };
        wait_for("the daemon", || {
            connect_unix(&daemon.path(), Duration::from_secs(1)).is_ok()
        });
        daemon
    }

    pub fn path(&self) -> PathBuf {
        self.dir.path().join("ops.sock")
    }

    pub fn shut_down(mut self) -> Error {
        drop(self.stop.take());
        self.thread.take().unwrap().join().unwrap().unwrap_err()
    }

    /// Sends one request on its own connection and returns the raw answer.
    fn raw(&self, line: &str) -> String {
        let mut stream = connect_unix(&self.path(), Duration::from_secs(10)).unwrap();
        write!(
            stream,
            "{line} HTTP/1.1\r\nHost: opscontrol\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
        )
        .unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).unwrap();
        answer
    }

    pub fn request(&self, line: &str) -> (u16, String) {
        let answer = self.raw(line);
        let (head, body) = answer.split_once("\r\n\r\n").unwrap();
        (
            head.split(' ').nth(1).unwrap().parse().unwrap(),
            body.to_owned(),
        )
    }

    fn settle(&self) {
        wait_for("settled workloads", || {
            self.server.registry.snapshot().iter().all(|entry| {
                !matches!(
                    entry.state,
                    WorkloadState::Starting | WorkloadState::Stopping
                )
            })
        });
    }
}

pub fn wait_for(what: &str, ready: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !ready() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Status line, headers and body of every route, method, redirect and refusal,
/// against a recording of the Go server.
#[test]
fn answers_match_the_go_server() {
    let daemon = Daemon::start(Arc::new(Scripted));
    let since = regex::Regex::new(r#""since":"[^"]*""#).unwrap();
    for case in golden("http.txt").trim_end().split("\n\n> ") {
        let case = case.trim_start_matches("> ");
        let (line, want) = case.split_once('\n').unwrap();
        daemon.settle();
        let answer = daemon.raw(line);
        let (head, body) = answer.split_once("\r\n\r\n").unwrap();
        let (status, headers) = head.split_once("\r\n").unwrap();
        let mut headers: Vec<&str> = headers
            .split("\r\n")
            .filter(|header| !header.starts_with("date:"))
            // hyper also states the length of a HEAD redirect and of a bad request.
            .filter(|header| !header.starts_with("content-length:") || want.contains(header))
            .collect();
        headers.sort_unstable();
        let body = since.replace_all(body, r#""since":"T""#);
        let got = format!("{status}\n{}\n{body}", headers.join("\n"));
        assert_eq!(got.trim_end(), want.trim_end(), "{line}");
    }
    assert_eq!(daemon.shut_down().kind(), ErrorKind::Canceled);
}

#[test]
fn health_lists_the_backend_and_the_allowlist() {
    let daemon = Daemon::start(Arc::new(FakeBackend::default()));
    let (status, body) = daemon.request("GET /v1/health");
    let health: HealthResponse = serde_json::from_str(&body).unwrap();
    assert_eq!(status, 200);
    assert!(health.ok && health.backend == "fake" && !health.allowlist.is_empty());
}

#[test]
fn a_refused_workload_never_reaches_the_backend() {
    let backend = Arc::new(FakeBackend::default());
    let daemon = Daemon::start(backend.clone());
    for name in ["fake-but-valid-name", "..%2Fbad", "ad%0a", "%2e%2e"] {
        let (status, body) = daemon.request(&format!("POST /v1/profiles/{name}/start"));
        assert_eq!(status, 400, "{name}");
        assert!(body.contains("allowlist"), "{body}");
    }
    assert_eq!(backend.starts.load(Ordering::SeqCst), 0);
}

#[test]
fn repeated_starts_run_the_backend_once() {
    let backend = Arc::new(FakeBackend::default());
    let daemon = Daemon::start(backend.clone());
    for _ in 0..3 {
        assert_eq!(
            daemon
                .request("POST /v1/profiles/ad/start?engagement=eng-1")
                .0,
            202
        );
    }
    daemon.settle();
    assert_eq!(backend.starts.load(Ordering::SeqCst), 1);
}

#[test]
fn concurrent_starts_run_the_backend_once() {
    let backend = Arc::new(FakeBackend {
        delay: Duration::from_millis(30),
        ..FakeBackend::default()
    });
    let daemon = Daemon::start(backend.clone());
    std::thread::scope(|scope| {
        for _ in 0..5 {
            scope.spawn(|| daemon.request("POST /v1/profiles/c2-sliver/start"));
        }
    });
    assert_eq!(backend.starts.load(Ordering::SeqCst), 1);
}

#[test]
fn a_disconnected_client_does_not_undo_a_start() {
    let backend = Arc::new(FakeBackend {
        delay: Duration::from_millis(50),
        ..FakeBackend::default()
    });
    let daemon = Daemon::start(backend.clone());
    for verb in ["start", "stop"] {
        let mut stream = connect_unix(&daemon.path(), Duration::from_secs(1)).unwrap();
        write!(
            stream,
            "POST /v1/profiles/ad/{verb} HTTP/1.1\r\nHost: x\r\n\r\n"
        )
        .unwrap();
        // The stop waits for the start's lock when its client goes away.
        std::thread::sleep(Duration::from_millis(20));
    }
    wait_for("the stop", || backend.stops.load(Ordering::SeqCst) == 1);
    daemon.settle();
    assert_eq!(
        daemon.server.registry.get("ad").unwrap().state,
        WorkloadState::Stopped
    );
}

#[test]
fn a_stop_after_a_start_answers_before_compose_ran() {
    let backend = Arc::new(FakeBackend::default());
    let daemon = Daemon::start(backend.clone());
    assert_eq!(daemon.request("POST /v1/profiles/ad/start").0, 202);
    let (status, body) = daemon.request("POST /v1/profiles/ad/stop");
    let handle: Handle = serde_json::from_str(&body).unwrap();
    assert_eq!((status, handle.state), (202, WorkloadState::Stopping));
    wait_for("the stop", || backend.stops.load(Ordering::SeqCst) == 1);
    assert_eq!(backend.starts.load(Ordering::SeqCst), 1);
}

#[test]
fn cleanup_stops_only_its_own_engagement() {
    let backend = Arc::new(FakeBackend::default());
    let daemon = Daemon::start(backend.clone());
    for (workload, engagement) in [
        ("ad", "eng-1"),
        ("c2-sliver", "eng-1"),
        ("reversing", "eng-2"),
    ] {
        let line = format!("POST /v1/profiles/{workload}/start?engagement={engagement}");
        assert_eq!(daemon.request(&line).0, 202);
    }
    daemon.settle();
    let (status, body) = daemon.request("POST /v1/engagements/eng-1/cleanup");
    let cleanup: CleanupResponse = serde_json::from_str(&body).unwrap();
    assert_eq!(status, 202);
    assert_eq!(cleanup.stopped, ["ad", "c2-sliver"]);
    assert_eq!(backend.stops.load(Ordering::SeqCst), 2);
    assert!(backend.running.lock().unwrap().contains("reversing"));
}

#[test]
fn cleanup_refuses_malformed_engagement_ids() {
    let backend = Arc::new(FakeBackend::default());
    let daemon = Daemon::start(backend.clone());
    let long = "a".repeat(129);
    for bad in ["../etc", "with%20space", "$(rm%20-rf)", "", &long] {
        let (status, _) = daemon.request(&format!("POST /v1/engagements/{bad}/cleanup"));
        assert!((300..500).contains(&status), "{bad}: {status}");
    }
    assert_eq!(backend.stops.load(Ordering::SeqCst), 0);
}

#[test]
fn the_list_reflects_the_registry() {
    let daemon = Daemon::start(Arc::new(FakeBackend::default()));
    assert_eq!(daemon.request("GET /v1/profiles"), (200, "[]\n".to_owned()));
    assert_eq!(
        daemon
            .request("POST /v1/profiles/ad/start?engagement=eng-xyz")
            .0,
        202
    );
    daemon.settle();
    let (_, body) = daemon.request("GET /v1/profiles");
    let list: Vec<WorkloadStatus> = serde_json::from_str(&body).unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].workload, "ad");
    assert_eq!(list[0].engagement_id, "eng-xyz");
    assert_eq!(list[0].state, WorkloadState::Running);
}
