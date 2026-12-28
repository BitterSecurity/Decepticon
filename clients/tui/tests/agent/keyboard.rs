//! Shortcuts that control a run over loopback HTTP; ported from
//! `useAgent.keybindings.test.tsx`.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes, to_bytes};
use axum::extract::Request;
use axum::response::Response;
use decepticon_tui::env::Env;
use decepticon_tui::hooks::agent::Agent;
use decepticon_tui::hooks::global_keys::{GlobalAction, GlobalContext, GlobalKeys};
use decepticon_tui::host::Host;
use decepticon_tui::terminal::Key;
use decepticon_tui::types::ScreenMode;
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};

use crate::common::reply_json;
use crate::local;
use crate::mock::{MockApi, MockChecks};

type Chunk = Result<Bytes, std::io::Error>;

struct StreamRequest {
    thread: String,
    body: Value,
    /// Dropped to end the stream.
    events: Option<mpsc::UnboundedSender<Chunk>>,
}

struct ControlRequest {
    /// Thread, run, action and wait.
    asked: [String; 4],
    answer: Option<oneshot::Sender<u16>>,
}

#[derive(Default)]
struct Log {
    streams: Vec<StreamRequest>,
    controls: Vec<ControlRequest>,
    unexpected: Vec<String>,
}

async fn control(log: &Mutex<Log>, thread: &str, run: &str, query: &str) -> Response {
    let value = |name: &str| {
        let pairs = query.split('&').filter_map(|pair| pair.split_once('='));
        let mut pairs = pairs.filter(|(key, _)| *key == name);
        pairs.next().map(|(_, value)| value.to_owned())
    };
    let (answer, answered) = oneshot::channel();
    log.lock().expect("log").controls.push(ControlRequest {
        asked: [
            thread.into(),
            run.into(),
            value("action").unwrap_or_default(),
            value("wait").unwrap_or_default(),
        ],
        answer: Some(answer),
    });
    match answered.await {
        Ok(204) | Err(_) => Response::builder()
            .status(204)
            .body(Body::empty())
            .expect("response"),
        Ok(status) => reply_json(status, &json!({ "message": "control rejected" })),
    }
}

fn stream(log: &Mutex<Log>, thread: &str, body: Value) -> Response {
    let (events, received) = mpsc::unbounded_channel::<Chunk>();
    log.lock().expect("log").streams.push(StreamRequest {
        thread: thread.into(),
        body,
        events: Some(events),
    });
    let chunks = futures::stream::unfold(received, |mut received| async {
        received.recv().await.map(|chunk| (chunk, received))
    });
    Response::builder()
        .header("content-type", "text/event-stream")
        .body(Body::from_stream(chunks))
        .expect("response")
}

async fn serve(log: Arc<Mutex<Log>>, request: Request) -> Response {
    let (method, uri) = (request.method().to_string(), request.uri().clone());
    let body = to_bytes(request.into_body(), usize::MAX)
        .await
        .expect("body");
    let path: Vec<&str> = uri.path().split('/').skip(1).collect();
    match (method.as_str(), path.as_slice()) {
        ("POST", ["threads"]) => reply_json(200, &json!({ "thread_id": "fixture-thread" })),
        ("POST", ["threads", thread, "runs", "stream"]) => stream(
            &log,
            thread,
            serde_json::from_slice(&body).expect("request"),
        ),
        ("POST", ["threads", thread, "runs", run, "cancel"]) => {
            control(&log, thread, run, uri.query().unwrap_or_default()).await
        }
        ("GET", ["threads", "fixture-thread", "state"]) => {
            reply_json(200, &json!({ "values": { "messages": [] } }))
        }
        _ => {
            let request = format!("{method} {}", uri.path());
            log.lock().expect("log").unexpected.push(request);
            reply_json(404, &json!({}))
        }
    }
}

struct Session {
    log: Arc<Mutex<Log>>,
    agent: Rc<Agent>,
    keys: RefCell<GlobalKeys>,
    now: Cell<i64>,
    exits: Cell<usize>,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.agent.dispose();
        self.server.abort();
        if !std::thread::panicking() {
            let log = self.log.lock().expect("log");
            assert_eq!(log.unexpected, Vec::<String>::new());
        }
    }
}

impl Session {
    /// A session whose first message reached the server.
    async fn start() -> Self {
        let log = Arc::new(Mutex::new(Log::default()));
        let shared = log.clone();
        let app = Router::new().fallback(move |request: Request| serve(shared.clone(), request));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("loopback listener");
        let url = format!("http://{}", listener.local_addr().expect("address"));
        let server = tokio::spawn(async move { axum::serve(listener, app).await.expect("server") });
        let env = [
            ("DECEPTICON_API_URL", url.as_str()),
            ("DECEPTICON_ASSISTANT_ID", "soundwave"),
            ("DECEPTICON_WORKSPACE_PATH", "/fixture"),
        ];
        let host = Host::new(Env::from_pairs(env)).expect("host");
        assert!(host.use_threads(Rc::new(MockApi::default())));
        let client = Rc::new(host.client(&url));
        let agent = Agent::new(host, client, Rc::new(MockChecks::default()), false);
        agent.start();
        agent.submit("local lifecycle fixture");
        let session = Self {
            log,
            agent,
            keys: RefCell::default(),
            now: Cell::new(1000),
            exits: Cell::new(0),
            server,
        };
        session.until(|session| session.streams() == 1).await;
        session
    }

    async fn until(&self, done: impl Fn(&Self) -> bool) {
        for _ in 0..500 {
            if done(self) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!(
            "never happened; state {}, error {:?}, events {:?}",
            self.state(),
            self.error(),
            self.contents()
        );
    }

    fn ctrl_c(&self) {
        let view = self.agent.view();
        let context = GlobalContext {
            run_state: view.run_state,
            has_queued: !view.queued.is_empty(),
            modal_active: false,
            draft_has_text: false,
            screen: ScreenMode::Prompt,
        };
        drop(view);
        let key = Key {
            ctrl: true,
            ..Key::default()
        };
        let actions = self
            .keys
            .borrow_mut()
            .handle("c", key, context, self.now.get());
        for action in actions {
            match action {
                GlobalAction::Interrupt => self.agent.interrupt(),
                GlobalAction::Cancel => self.agent.cancel(),
                GlobalAction::Exit => self.exits.set(self.exits.get() + 1),
                GlobalAction::ClearQueue => self.agent.clear_queued_message(),
                GlobalAction::Notice(text) => self.agent.add_system_event(text),
                action => panic!("unexpected {action:?}"),
            }
        }
    }

    fn emit(&self, index: usize, event: &str, data: &Value) {
        let log = self.log.lock().expect("log");
        let events = log.streams[index].events.as_ref().expect("open stream");
        // The client may have left the stream already.
        let _ = events.send(Ok(format!("event: {event}\ndata: {data}\n\n").into()));
    }

    fn metadata(&self, index: usize, run: &str) {
        self.emit(index, "metadata", &json!({ "run_id": run }));
    }

    fn says(&self, index: usize, content: &str) {
        let message = json!({ "messages": [{ "type": "ai", "content": content }] });
        self.emit(index, "values", &message);
    }

    fn end(&self, index: usize) {
        self.log.lock().expect("log").streams[index].events = None;
    }

    fn acknowledge(&self, index: usize, status: u16) {
        let answer = self.log.lock().expect("log").controls[index].answer.take();
        // The client may have given up on the request already.
        let _ = answer.expect("open request").send(status);
    }

    fn streams(&self) -> usize {
        self.log.lock().expect("log").streams.len()
    }

    fn controls(&self) -> Vec<[String; 4]> {
        let log = self.log.lock().expect("log");
        log.controls
            .iter()
            .map(|control| control.asked.clone())
            .collect()
    }

    async fn asked(&self, count: usize) {
        self.until(|session| session.controls().len() == count)
            .await;
    }

    fn contents(&self) -> Vec<String> {
        let view = self.agent.view();
        view.events
            .iter()
            .map(|event| event.content.clone())
            .collect()
    }

    fn has(&self, content: &str) -> bool {
        self.contents().iter().any(|text| text == content)
    }

    fn mentions(&self, parts: &[&str]) -> bool {
        let contents = self.contents();
        contents
            .iter()
            .any(|text| parts.iter().any(|part| text.contains(part)))
    }

    async fn sees(&self, content: &str) {
        self.until(|session| session.has(content)).await;
    }

    fn state(&self) -> &'static str {
        self.agent.view().run_state.as_str()
    }

    fn error(&self) -> Option<String> {
        self.agent.view().error.clone()
    }

    fn queued(&self) -> Vec<String> {
        self.agent.view().queued.clone()
    }
}

fn asked(run: &str, action: &str) -> [String; 4] {
    ["fixture-thread", run, action, "1"].map(Into::into)
}

#[tokio::test]
async fn hard_cancels_the_same_run_when_double_ctrl_c_precedes_metadata() {
    local(async {
        let session = Session::start().await;
        session.agent.enqueue("must not restart");
        session.ctrl_c();
        session.ctrl_c();
        assert!(session.controls().is_empty());
        assert!(session.queued().is_empty());
        assert!(!session.has("Cancelled."));
        session.agent.submit("blocked while cancelling");
        session.agent.resume(None, false);
        session.agent.answer_question("blocked".into());
        assert!(!session.agent.select_assistant("decepticon", None).await);
        session.says(0, "discarded before metadata");
        session.metadata(0, "delayed-run");
        session.asked(1).await;
        assert_eq!(session.controls(), [asked("delayed-run", "rollback")]);
        assert!(!session.has("Cancelled."));
        session.acknowledge(0, 204);
        session.sees("Cancelled.").await;
        session.says(0, "discarded late completion");
        session.end(0);
        session.agent.resume(None, false);
        assert_eq!((session.state(), session.error()), ("idle", None));
        assert!(!session.mentions(&["discarded", "Paused.", "Could not pause:"]));
        assert_eq!((session.streams(), session.exits.get()), (1, 0));
    })
    .await;
}

#[tokio::test]
async fn keeps_hard_cancellation_final_after_a_delayed_pause_response() {
    for status in [204, 400] {
        local(async {
            let session = Session::start().await;
            session.metadata(0, "ack-run");
            // A visible event proves that the metadata before it was read.
            let draft = json!([{ "type": "ai", "id": "draft", "content": "working" }]);
            session.emit(0, "messages/partial", &draft);
            session
                .until(|session| session.agent.view().streaming_text == "working")
                .await;
            session.agent.enqueue("must not restart");
            session.ctrl_c();
            session.asked(1).await;
            session.ctrl_c();
            session.asked(2).await;
            let expected = [asked("ack-run", "interrupt"), asked("ack-run", "rollback")];
            assert_eq!(session.controls(), expected);
            session.acknowledge(0, status);
            session.says(0, "late completion");
            session.end(0);
            assert!(!session.has("Cancelled."));
            session.acknowledge(1, 204);
            session.sees("Cancelled.").await;
            session.agent.resume(None, false);
            assert_eq!((session.state(), session.error()), ("idle", None));
            assert!(session.agent.view().active_question.is_none());
            assert_eq!(session.agent.view().streaming_text, "");
            assert!(session.queued().is_empty());
            assert!(!session.mentions(&["late completion", "Paused.", "Could not pause:"]));
            assert_eq!(session.streams(), 1);
        })
        .await;
    }
}

#[tokio::test]
async fn keeps_the_run_and_its_shortcut_when_the_stream_ends_before_the_pause_is_acknowledged() {
    local(async {
        let session = Session::start().await;
        session.metadata(0, "ended-before-ack");
        session.ctrl_c();
        session.asked(1).await;
        session.says(0, "completion while pausing");
        session.end(0);
        session.sees("completion while pausing").await;
        assert_eq!(session.state(), "streaming");
        session.ctrl_c();
        session.asked(2).await;
        assert_eq!(session.controls()[1], asked("ended-before-ack", "rollback"));
        session.acknowledge(0, 204);
        session.acknowledge(1, 204);
        session.sees("Cancelled.").await;
        assert_eq!((session.state(), session.error()), ("idle", None));
        assert!(!session.mentions(&["Paused."]));
        assert_eq!(session.streams(), 1);
    })
    .await;
}

#[tokio::test]
async fn reports_a_rejected_pause_without_stopping_the_stream() {
    local(async {
        let session = Session::start().await;
        session.metadata(0, "rejected-pause");
        session.ctrl_c();
        session.asked(1).await;
        session.acknowledge(0, 400);
        session.until(|session| session.error().is_some()).await;
        let error = session.error().unwrap_or_default();
        assert!(error.starts_with("Could not pause:"), "{error}");
        assert_eq!(session.state(), "streaming");
        assert!(!session.mentions(&["Paused.", "Cancelled."]));
        session.says(0, "normal completion after rejection");
        session.end(0);
        session.sees("normal completion after rejection").await;
        session.until(|session| session.state() == "idle").await;
    })
    .await;
}

#[tokio::test]
async fn does_not_report_cancellation_when_rollback_is_rejected() {
    local(async {
        let session = Session::start().await;
        session.metadata(0, "rejected-rollback");
        session.ctrl_c();
        session.asked(1).await;
        session.ctrl_c();
        session.asked(2).await;
        session.acknowledge(0, 204);
        session.acknowledge(1, 400);
        session.until(|session| session.error().is_some()).await;
        let error = session.error().unwrap_or_default();
        let reason = error.split_once("server cancellation could not be confirmed:");
        let (_, reason) = reason.expect("reason");
        assert!(reason.contains("The run may still be active."), "{error}");
        assert!(!session.has("Cancelled."));
        assert_eq!(session.state(), "idle");
    })
    .await;
}

#[tokio::test]
async fn reports_an_unidentified_ended_stream_without_claiming_cancellation() {
    local(async {
        let session = Session::start().await;
        session.ctrl_c();
        session.ctrl_c();
        session.end(0);
        session.until(|session| session.error().is_some()).await;
        let error = session.error().unwrap_or_default();
        assert!(error.contains("No run ID was received."), "{error}");
        assert!(session.controls().is_empty());
        assert!(!session.has("Cancelled."));
        assert_eq!(session.state(), "idle");
    })
    .await;
}

#[tokio::test]
async fn pauses_with_one_ctrl_c_and_resumes_on_the_same_thread() {
    local(async {
        let session = Session::start().await;
        session.metadata(0, "paused-run");
        session.ctrl_c();
        session.asked(1).await;
        assert_eq!(session.state(), "streaming");
        assert_eq!(session.controls(), [asked("paused-run", "interrupt")]);
        session.acknowledge(0, 204);
        session.until(|session| session.state() == "paused").await;
        session.agent.resume(Some("operator feedback"), false);
        session.until(|session| session.streams() == 2).await;
        {
            let log = session.log.lock().expect("log");
            assert_eq!(log.streams[1].thread, "fixture-thread");
            assert_eq!(
                log.streams[1].body["command"]["resume"],
                "operator feedback"
            );
        }
        session.metadata(1, "resumed-run");
        session.says(1, "resumed completion");
        session.end(1);
        session.until(|session| session.state() == "idle").await;
        assert!(session.has("resumed completion"));
        assert_eq!(session.controls().len(), 1);
    })
    .await;
}

#[tokio::test]
async fn does_not_cancel_an_old_checkpoint_before_a_resumed_run_sent_metadata() {
    local(async {
        let session = Session::start().await;
        session.metadata(0, "old-checkpoint-run");
        session.ctrl_c();
        session.asked(1).await;
        session.acknowledge(0, 204);
        session.until(|session| session.state() == "paused").await;
        session.agent.resume(None, false);
        session.until(|session| session.streams() == 2).await;
        session.now.set(2000);
        session.ctrl_c();
        session.ctrl_c();
        session.metadata(1, "new-resumed-run");
        session.asked(2).await;
        assert_eq!(session.controls()[1], asked("new-resumed-run", "rollback"));
        session.acknowledge(1, 204);
        session.sees("Cancelled.").await;
        assert_eq!(session.state(), "idle");
    })
    .await;
}

#[tokio::test]
async fn keeps_a_mode_switch_and_its_queued_message_during_double_ctrl_c() {
    local(async {
        let session = Session::start().await;
        session.metadata(0, "switch-run");
        session.agent.enqueue("belongs to original mode");
        let agent = session.agent.clone();
        let switching =
            tokio::task::spawn_local(
                async move { agent.select_assistant("decepticon", None).await },
            );
        session.asked(1).await;
        session.ctrl_c();
        session.ctrl_c();
        assert!(!session.agent.select_assistant("autobot", None).await);
        assert_eq!(session.agent.view().assistant_id, "soundwave");
        assert_eq!(session.queued(), ["belongs to original mode"]);
        assert_eq!(session.controls().len(), 1);
        session.acknowledge(0, 204);
        assert!(switching.await.expect("switch"));
        assert!(session.agent.select_assistant("soundwave", None).await);
        assert_eq!(session.agent.view().assistant_id, "soundwave");
        assert_eq!(session.state(), "paused");
        assert_eq!(session.queued(), ["belongs to original mode"]);
        assert_eq!(session.controls(), [asked("switch-run", "interrupt")]);
        assert_eq!(session.streams(), 1);
    })
    .await;
}
