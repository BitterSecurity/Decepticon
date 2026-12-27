//! A graph server that answers by the text of the message.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::response::Response;
use futures::StreamExt;
use futures::channel::mpsc::{UnboundedSender, unbounded};
use serde_json::{Value, json};
use tokio::runtime::Runtime;

use crate::common::{Seen, Server, reply, reply_json};

type Chunk = Result<Bytes, std::io::Error>;

#[derive(Default)]
struct Thread {
    messages: Vec<Value>,
    /// Streams that stay open until their run is cancelled.
    held: Vec<UnboundedSender<Chunk>>,
}

type Shared = Arc<Mutex<Thread>>;

pub struct Backend {
    /// Dropped before the runtime that runs it.
    server: Server,
    _runtime: Runtime,
}

fn frame(event: &str, data: &Value) -> Bytes {
    Bytes::from(format!("event: {event}\ndata: {data}\n\n"))
}

fn ai(id: &str, text: &str) -> Value {
    json!({ "type": "ai", "id": id, "content": text, "tool_calls": [] })
}

fn values(messages: &[Value]) -> (&'static str, Value) {
    ("values", json!({ "messages": messages }))
}

fn delta(text: &str) -> (&'static str, Value) {
    (
        "messages",
        json!([{ "type": "AIMessageChunk", "id": "live", "content": text }, {}]),
    )
}

const QUESTION: &str = "Which host should be scanned next?";

fn question() -> Value {
    json!({ "type": "ask_user_question", "id": "question-1", "question": QUESTION, "header": "Scope",
        "options": [{ "label": "alpha", "description": "The web server" },
                    { "label": "beta", "description": "The database" }],
        "multi_select": false, "allow_other": true })
}

/// The messages up to the question.
fn scan() -> Vec<Value> {
    let call = json!([{ "id": "call-1", "name": "bash", "args": { "command": "nmap -sV alpha" } }]);
    vec![
        json!({ "type": "human", "id": "h1", "content": "scan" }),
        json!({ "type": "ai", "id": "a1", "content": "I will scan the **first** host.", "tool_calls": call }),
        json!({ "type": "tool", "id": "t1", "tool_call_id": "call-1", "name": "bash", "status": "success",
            "content": "PORT   STATE SERVICE\n22/tcp open  ssh\n80/tcp open  http" }),
    ]
}

fn delegated() -> Vec<(&'static str, Value)> {
    let tagged = |kind: &str, more: Value| {
        let mut event = json!({ "type": kind, "agent": "recon", "session_id": "s-1" });
        for (name, value) in more.as_object().expect("members") {
            event[name] = value.clone();
        }
        ("custom", event)
    };
    vec![
        tagged("subagent_start", json!({ "prompt": "Find open ports" })),
        tagged(
            "subagent_tool_call",
            json!({ "tool": "bash", "args": { "command": "id" } }),
        ),
        tagged(
            "subagent_tool_result",
            json!({ "tool": "bash", "args": { "command": "id" }, "content": "uid=0(root)", "status": "success" }),
        ),
        tagged("subagent_message", json!({ "text": "Two ports are open." })),
        tagged(
            "subagent_end",
            json!({ "elapsed": 1500, "cancelled": false, "error": false }),
        ),
        values(&[
            json!({ "type": "human", "content": "delegate" }),
            ai("a9", "Delegation finished."),
        ]),
    ]
}

/// The events of a run and whether its stream then stays open. State holds only
/// what the run adds.
fn script(body: &Value) -> (Vec<(&'static str, Value)>, bool) {
    if let Some(answer) = body["command"].get("resume") {
        let text = format!("Scanning {answer} next.\n\n- port 22\n- port 80");
        return (vec![delta("Scan"), values(&[ai("a2", &text)])], false);
    }
    let message = body["input"]["messages"][0]["content"]
        .as_str()
        .unwrap_or_default();
    match message {
        "scan" => {
            let messages = scan();
            let events = vec![
                values(&messages[..2]),
                values(&messages),
                ("custom", question()),
            ];
            (events, false)
        }
        "ask" => {
            let mut question = question();
            question["id"] = "question-2".into();
            (
                vec![values(&[ai("a6", "One more.")]), ("custom", question)],
                false,
            )
        }
        "hold" => (vec![delta("Working on it")], true),
        "delegate" => (delegated(), false),
        "fail" => (
            vec![("error", json!({ "message": "The model is overloaded" }))],
            false,
        ),
        "long" => {
            let lines: Vec<String> = (1..=60).map(|line| format!("- line {line}")).collect();
            (vec![values(&[ai("a5", &lines.join("\n"))])], false)
        }
        _ => {
            let answer = format!("You said: {message}");
            (
                vec![delta("You"), delta(" said"), values(&[ai("a0", &answer)])],
                false,
            )
        }
    }
}

fn stream(body: &Value, thread: &Shared) -> Response {
    let (mut events, open) = script(body);
    let earlier = thread.lock().expect("thread").messages.clone();
    for (_, data) in events.iter_mut().filter(|(name, _)| *name == "values") {
        let added = data["messages"].as_array().expect("messages");
        let all = [earlier.as_slice(), added].concat();
        thread.lock().expect("thread").messages = all.clone();
        data["messages"] = all.into();
    }
    let (sender, receiver) = unbounded();
    let first = futures::stream::iter([("metadata", json!({ "run_id": "run-1" }))]);
    let events = first
        .chain(futures::stream::iter(events))
        .then(|(name, data)| async move {
            tokio::time::sleep(Duration::from_millis(60)).await;
            Ok(frame(name, &data))
        });
    if open {
        thread.lock().expect("thread").held.push(sender);
    }
    let mut response = reply(
        200,
        "text/event-stream",
        Body::from_stream(events.chain(receiver)),
    );
    let location = "/threads/thread-1/runs/run-1".parse().expect("header");
    response.headers_mut().insert("content-location", location);
    response
}

fn answer(request: &Seen, thread: &Shared) -> Response {
    let path = request.url.split('?').next().unwrap_or_default();
    match (request.method.as_str(), path) {
        (_, "/ok") => reply_json(200, &json!({ "ok": true })),
        ("POST", "/threads") => {
            reply_json(200, &json!({ "thread_id": "thread-1", "metadata": {} }))
        }
        ("PATCH", "/threads/thread-1") => reply_json(200, &json!({ "thread_id": "thread-1" })),
        ("GET", "/threads/thread-1") => reply_json(
            200,
            &json!({ "thread_id": "thread-1", "status": "idle",
            "metadata": { "assistantId": "soundwave", "engagement_name": "acme", "workspace_path": "/w", "title": "Earlier" } }),
        ),
        ("GET", "/threads/thread-1/state") => reply_json(
            200,
            &json!({ "values": { "messages": scan() }, "next": [], "tasks": [] }),
        ),
        ("POST", "/threads/search") => reply_json(
            200,
            &json!([{ "thread_id": "thread-1", "status": "idle",
            "created_at": "2026-01-02T03:04:05Z", "updated_at": "2026-01-02T03:04:05Z",
            "metadata": { "assistantId": "soundwave", "engagement_name": "acme", "workspace_path": "/w", "title": "Earlier" } }]),
        ),
        ("POST", "/threads/thread-1/runs/stream") => stream(&request.json(), thread),
        ("POST", "/threads/thread-1/runs/run-1/cancel") => {
            thread.lock().expect("thread").held.clear();
            reply_json(200, &json!({}))
        }
        ("GET", "/_decepticon/roles/soundwave/purpose") => {
            reply_json(200, &json!({ "role": "soundwave", "purpose": "planning" }))
        }
        _ => reply_json(503, &json!({ "detail": "unavailable" })),
    }
}

impl Backend {
    pub fn start() -> Self {
        let runtime = Runtime::new().expect("runtime");
        let thread = Shared::default();
        let server = runtime.block_on(Server::start(move |request| answer(request, &thread)));
        Self {
            server,
            _runtime: runtime,
        }
    }

    pub fn url(&self) -> &str {
        &self.server.url
    }

    /// The requests other than polling, as method, URL and body.
    pub fn requests(&self) -> Vec<Value> {
        let mut requests = self.server.requests();
        // Nothing waits for these, so they can overtake others.
        requests.sort_by_key(|seen| {
            seen.url.contains("cancel?wait=0") || seen.url == "/_decepticon/bundles"
        });
        let polled = |seen: &Seen| seen.url == "/ok" || seen.url.starts_with("/notifications");
        requests
            .iter()
            .filter(|seen| !polled(seen))
            .map(|seen| json!([seen.method, seen.url, seen.body]))
            .collect()
    }
}
