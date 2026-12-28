//! A scripted server and prerequisite checks.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;
use std::time::Duration;

use decepticon_tui::api::{
    ApiFuture, EventStream, GraphApi, JoinOptions, RunPayload, StreamPart, ThreadSearch,
};
use decepticon_tui::commands::role_purpose::RolePurpose;
use decepticon_tui::env::Env;
use decepticon_tui::error::{Error, Result};
use decepticon_tui::hooks::agent::{Agent, Checks};
use decepticon_tui::host::Host;
use decepticon_tui::signal::AbortSignal;
use decepticon_tui::streaming::derive_sub_agent_sessions;
use futures::StreamExt;
use serde_json::{Value, json};

pub type Events = futures::channel::mpsc::UnboundedSender<Result<StreamPart>>;

pub fn event(name: &str, data: Value) -> StreamPart {
    StreamPart {
        id: None,
        event: name.into(),
        data,
    }
}

pub fn custom(data: Value) -> StreamPart {
    event("custom", data)
}

pub fn values(messages: Value) -> StreamPart {
    event("values", json!({ "messages": messages }))
}

pub fn metadata(run: &str) -> StreamPart {
    event("metadata", json!({ "run_id": run }))
}

pub fn completed() -> StreamPart {
    values(json!([{ "type": "ai", "content": "Completed" }]))
}

pub fn question(id: &str, text: &str) -> StreamPart {
    custom(json!({ "type": "ask_user_question", "id": id, "question": text }))
}

fn play(events: Vec<StreamPart>) -> EventStream {
    futures::stream::iter(events.into_iter().map(Ok)).boxed_local()
}

/// Let every timer and task finish.
pub async fn settle() {
    tokio::time::sleep(Duration::from_secs(120)).await;
}

/// Let ready tasks run without reaching any timer.
pub async fn flush() {
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
}

pub struct Run {
    pub thread: String,
    pub assistant: String,
    pub payload: RunPayload,
}

impl Run {
    pub fn input(&self) -> Value {
        self.payload.input.clone().unwrap_or_default()
    }

    pub fn message(&self) -> Value {
        self.input()["messages"][0]["content"].clone()
    }

    pub fn command(&self) -> Value {
        self.payload.command.clone().unwrap_or_default()
    }

    pub fn configurable(&self) -> Value {
        self.payload.config.clone().unwrap_or_default()["configurable"].clone()
    }
}

pub struct Cancel {
    pub thread: String,
    pub run: String,
    pub wait: bool,
    pub action: String,
    pub signal: AbortSignal,
}

/// Checkpoint for a thread.
pub type StateOf = fn(&str) -> Value;

type Script<T> = RefCell<VecDeque<ApiFuture<T>>>;

/// Scripted replies run first; afterwards every call succeeds.
#[derive(Default)]
pub struct MockApi {
    pub creates: Script<Value>,
    pub created: RefCell<Vec<Value>>,
    pub streams: RefCell<VecDeque<EventStream>>,
    /// After the scripted streams, complete each run with one new message.
    pub always_complete: Cell<usize>,
    pub runs: RefCell<Vec<Run>>,
    pub cancel_replies: Script<Value>,
    pub cancels: RefCell<Vec<Cancel>>,
    pub states: Script<Value>,
    pub default_state: RefCell<Option<StateOf>>,
    pub state_reads: RefCell<Vec<String>>,
    pub threads: RefCell<VecDeque<Result<Value>>>,
    pub validated: Cell<usize>,
    pub searches: RefCell<VecDeque<Result<Value>>>,
    pub touched: RefCell<Vec<String>>,
}

pub fn ready<T: 'static>(value: Result<T>) -> ApiFuture<T> {
    Box::pin(async move { value })
}

pub fn saved(id: &str, assistant: &str, workspace: &str) -> Value {
    json!({ "thread_id": id, "updated_at": "today", "metadata": {
        "assistantId": assistant, "engagement_name": "eng-abc", "workspace_path": workspace, "title": id } })
}

impl MockApi {
    pub fn play(&self, events: Vec<StreamPart>) {
        self.streams.borrow_mut().push_back(play(events));
    }

    /// The next run's stream, driven by the test.
    pub fn control(&self) -> Events {
        let (sender, receiver) = futures::channel::mpsc::unbounded();
        self.streams.borrow_mut().push_back(receiver.boxed_local());
        sender
    }

    pub fn create_as(&self, ids: &[&str]) {
        let replies = ids.iter().map(|id| ready(Ok(json!({ "thread_id": id }))));
        self.creates.borrow_mut().extend(replies);
    }

    pub fn run_count(&self) -> usize {
        self.runs.borrow().len()
    }
}

impl GraphApi for MockApi {
    fn create_thread(&self, metadata: Value) -> ApiFuture<Value> {
        self.created.borrow_mut().push(metadata);
        let next = self.creates.borrow_mut().pop_front();
        next.unwrap_or_else(|| ready(Ok(json!({ "thread_id": "thread-1" }))))
    }

    fn update_thread(&self, thread_id: &str, _: Value) -> ApiFuture<Value> {
        self.touched.borrow_mut().push(thread_id.into());
        ready(Ok(json!({})))
    }

    fn get_thread(&self, thread_id: &str, _: AbortSignal) -> ApiFuture<Value> {
        self.validated.set(self.validated.get() + 1);
        let next = self.threads.borrow_mut().pop_front();
        ready(next.unwrap_or_else(|| Ok(saved(thread_id, "soundwave", "/tmp/ws"))))
    }

    fn search_threads(&self, _: ThreadSearch) -> ApiFuture<Value> {
        ready(
            self.searches
                .borrow_mut()
                .pop_front()
                .unwrap_or_else(|| Ok(json!([]))),
        )
    }

    fn get_state(&self, thread_id: &str, _: AbortSignal) -> ApiFuture<Value> {
        self.state_reads.borrow_mut().push(thread_id.into());
        let next = self.states.borrow_mut().pop_front();
        let state = self
            .default_state
            .borrow()
            .map_or_else(|| json!({ "values": {} }), |state| state(thread_id));
        next.unwrap_or_else(|| ready(Ok(state)))
    }

    fn cancel_run(
        &self,
        thread: &str,
        run: &str,
        wait: bool,
        action: &str,
        signal: AbortSignal,
    ) -> ApiFuture<Value> {
        let call = Cancel {
            thread: thread.into(),
            run: run.into(),
            wait,
            action: action.into(),
            signal,
        };
        self.cancels.borrow_mut().push(call);
        let next = self.cancel_replies.borrow_mut().pop_front();
        next.unwrap_or_else(|| ready(Ok(Value::Null)))
    }

    fn stream_run(&self, thread: &str, assistant: &str, payload: RunPayload) -> EventStream {
        self.runs.borrow_mut().push(Run {
            thread: thread.into(),
            assistant: assistant.into(),
            payload,
        });
        if let Some(stream) = self.streams.borrow_mut().pop_front() {
            return stream;
        }
        match self.always_complete.get() {
            0 => play(Vec::new()),
            count => {
                self.always_complete.set(count + 1);
                let messages = (0..count)
                    .map(|index| json!({ "type": "ai", "content": format!("Completed {index}") }));
                play(vec![values(messages.collect())])
            }
        }
    }

    fn join_stream(&self, _: &str, _: &str, _: JoinOptions) -> EventStream {
        play(Vec::new())
    }
}

#[derive(Default)]
pub struct MockChecks {
    pub graphs: RefCell<VecDeque<Result<bool>>>,
    pub graph_calls: RefCell<Vec<String>>,
    pub catalog: RefCell<VecDeque<Result<Value>>>,
    pub lookups: RefCell<Vec<String>>,
    pub purposes: RefCell<VecDeque<RolePurpose>>,
    pub purpose_calls: RefCell<Vec<String>>,
    pub red: RefCell<VecDeque<Error>>,
    pub red_calls: Cell<usize>,
    pub blue: RefCell<VecDeque<bool>>,
    pub blue_default: Cell<bool>,
}

impl Checks for MockChecks {
    fn graph_registered(&self, assistant: &str) -> ApiFuture<bool> {
        self.graph_calls.borrow_mut().push(assistant.into());
        ready(self.graphs.borrow_mut().pop_front().unwrap_or(Ok(true)))
    }

    fn find_assistant(&self, assistant: &str) -> ApiFuture<Value> {
        self.lookups.borrow_mut().push(assistant.into());
        ready(
            self.catalog
                .borrow_mut()
                .pop_front()
                .unwrap_or_else(|| Ok(json!([]))),
        )
    }

    fn role_purpose(&self, assistant: &str) -> ApiFuture<RolePurpose> {
        self.purpose_calls.borrow_mut().push(assistant.into());
        let purpose = self.purposes.borrow_mut().pop_front();
        ready(Ok(purpose.unwrap_or(match assistant {
            "decepticon_intake" => RolePurpose::Intake,
            "soundwave" => RolePurpose::Planning,
            "autobot" => RolePurpose::Observation,
            _ => RolePurpose::Execution,
        })))
    }

    fn red_approved(&self) -> Result<()> {
        self.red_calls.set(self.red_calls.get() + 1);
        self.red.borrow_mut().pop_front().map_or(Ok(()), Err)
    }

    fn blue_ready(&self) -> ApiFuture<bool> {
        ready(Ok(self
            .blue
            .borrow_mut()
            .pop_front()
            .unwrap_or(self.blue_default.get())))
    }
}

pub struct Fixture {
    pub host: Rc<Host>,
    pub api: Rc<MockApi>,
    pub checks: Rc<MockChecks>,
    pub agent: Rc<Agent>,
}

/// The original suite's environment.
const ENV: [(&str, &str); 7] = [
    ("DECEPTICON_API_URL", "http://localhost:2024"),
    ("DECEPTICON_ASSISTANT_ID", "soundwave"),
    ("DECEPTICON_ENGAGEMENT", "eng-abc"),
    ("DECEPTICON_WORKSPACE_PATH", "/tmp/ws"),
    ("DECEPTICON_TARGET_TYPE", "web_url"),
    ("DECEPTICON_TARGET", "https://target.example"),
    ("DECEPTICON_AUTHORIZATION_CONFIRMED", "true"),
];

impl Fixture {
    pub fn new() -> Self {
        Self::with(&[], false, |_, _| {})
    }

    /// Prepare the mocks before the agent starts restoring.
    pub fn with(
        env: &[(&str, &str)],
        resume: bool,
        prepare: impl FnOnce(&MockApi, &MockChecks),
    ) -> Self {
        let pairs = ENV.iter().chain(env).copied();
        let host = Host::new(Env::from_pairs(pairs)).expect("host");
        let (api, checks) = (Rc::new(MockApi::default()), Rc::new(MockChecks::default()));
        prepare(&api, &checks);
        assert!(host.use_threads(api.clone()));
        let agent = Agent::new(host.clone(), api.clone(), checks.clone(), resume);
        agent.start();
        Self {
            host,
            api,
            checks,
            agent,
        }
    }

    pub async fn submit(&self, message: &str) {
        self.agent.submit(message);
        settle().await;
    }

    pub async fn select(&self, assistant: &str) -> bool {
        self.agent.select_assistant(assistant, None).await
    }

    /// Continue a paused run by `resume` or `answer`.
    pub async fn reply(&self, method: &str, value: &str) {
        match method {
            "submit" => self.agent.submit(value),
            "resume" => self.agent.resume(Some(value), false),
            _ => self.agent.answer_question(value.into()),
        }
        settle().await;
    }

    pub fn contents(&self) -> Vec<String> {
        self.agent
            .view()
            .events
            .iter()
            .map(|event| event.content.clone())
            .collect()
    }

    pub fn has(&self, content: &str) -> bool {
        self.contents().iter().any(|text| text.contains(content))
    }

    pub fn last(&self) -> String {
        self.contents().pop().unwrap_or_default()
    }

    pub fn notices(&self) -> Vec<String> {
        let view = self.agent.view();
        let system = view
            .events
            .iter()
            .filter(|event| event.kind.as_str() == "system");
        system.map(|event| event.content.clone()).collect()
    }

    pub fn error(&self) -> String {
        self.agent.view().error.clone().unwrap_or_default()
    }

    pub fn state(&self) -> &'static str {
        self.agent.view().run_state.as_str()
    }

    pub fn assistant(&self) -> String {
        self.agent.view().assistant_id.clone()
    }

    pub fn thread(&self) -> Option<String> {
        self.agent.view().thread_id.clone()
    }

    pub fn question_id(&self) -> Option<String> {
        self.agent
            .view()
            .active_question
            .as_ref()
            .map(|question| question.source_id.clone())
    }

    pub fn queued(&self) -> Vec<String> {
        self.agent.view().queued.clone()
    }

    /// Sub-agent sessions as `[agent, description, status, tools, contents]`.
    pub fn sessions(&self) -> Value {
        let view = self.agent.view();
        derive_sub_agent_sessions(&view.events)
            .iter()
            .map(|session| {
                let content = |id: &String| {
                    let event = view
                        .events
                        .iter()
                        .find(|event| event.id == *id)
                        .expect("event");
                    Value::from(event.content.clone())
                };
                let contents: Vec<Value> = session.event_ids.iter().map(content).collect();
                let status = format!("{:?}", session.status).to_lowercase();
                json!([
                    session.agent,
                    session.description,
                    status,
                    session.tool_count,
                    contents
                ])
            })
            .collect()
    }
}

/// Emit one event and let the agent apply it.
pub async fn emit(stream: &Events, event: StreamPart) {
    stream.unbounded_send(Ok(event)).expect("open stream");
    flush().await;
}
