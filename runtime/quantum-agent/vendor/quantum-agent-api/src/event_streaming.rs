//! v2 event streaming (thread-centric protocol routes, `langgraph_api/api/event_streaming.py`
//! and `langgraph_api/event_streaming/`; `FF_V2_EVENT_STREAMING`, on by default upstream):
//!
//! - `POST /threads/{thread_id}/stream/events`: an SSE stream of protocol events for the
//!   thread, filtered by an `EventStreamRequest` body (`channels`, `namespaces`, `depth`,
//!   `since`). The connection is the subscription.
//! - `WS /threads/{thread_id}/stream/events`: full duplex; commands in, responses and events
//!   out, `subscription.subscribe` / `subscription.unsubscribe` for the socket's lifetime.
//! - `POST /threads/{thread_id}/commands`: one command (`run.start`, `input.respond`, …) as
//!   JSON request/response; events are observed over the stream route.
//!
//! Each connection owns a `Manager` (`ThreadRunManager`) that reads the thread's event stream
//! from its beginning (the retained events of the thread's runs, then live) and binds one
//! `Session` (`EventStreamingSession`) per run, which turns the run's events into protocol
//! events (`{type: "event", event_id, seq, method, params: {namespace, timestamp, data}}`).
//!
//! Upstream runs a v2 run through langgraph's native v3 stream (`astream_events(version="v3")`)
//! with the built-in transformers (values, lifecycle from `tasks`, messages) plus a graph's own;
//! here a run is an ordinary server run streaming `values` and `tasks` (subgraphs included),
//! and the built-in `ValuesTransformer` / `LifecycleTransformer` behavior is applied to those
//! events when they are normalized. Graphs served here have no stream transformers, so — as
//! upstream for a graph without them — there are no `updates` / `custom` / `checkpoints` /
//! `tasks` / `tools` events, and `messages` carries only chat-model streams (none here).

use std::collections::{HashMap, HashSet, VecDeque};
use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use bytes::Bytes;
use indexmap::IndexMap;
use serde_json::{Map, Value, json};
use tokio::sync::mpsc;

use crate::auth::ReqAuth;
use crate::model::{Run, RunStatus, ThreadStatus};
use crate::runs::{RunRequest, SseEvent, create_run, id_key};
use crate::state::App;

/// `/threads/{thread_id}/stream/events` (POST: SSE, GET: WebSocket) and
/// `/threads/{thread_id}/commands`.
pub fn routes() -> Router<App> {
    Router::new()
        .route("/threads/{thread_id}/stream/events", post(thread_events).get(thread_websocket))
        .route("/threads/{thread_id}/commands", post(thread_command))
}

// ------------------------------------------------------------------------------ constants

/// `SUPPORTED_CHANNELS`.
const SUPPORTED_CHANNELS: &[&str] = &["values", "updates", "checkpoints", "messages", "tools", "custom", "lifecycle", "input", "tasks"];

/// `DEFAULT_RUN_STREAM_MODES` (recorded as the run's `stream_mode`).
const DEFAULT_RUN_STREAM_MODES: &[&str] = &["values", "updates", "messages", "tools", "lifecycle", "custom", "tasks", "checkpoints"];

/// `EVENT_STREAMING_V2_CONFIG_KEY`.
const V2_CONFIG_KEY: &str = "__event_streaming_v2";

/// `DEFAULT_MAX_BUFFER_SIZE` / `LSD_PROTOCOL_V2_BUFFER_SIZE`.
fn max_buffer_size() -> usize {
    std::env::var("LSD_PROTOCOL_V2_BUFFER_SIZE").ok().and_then(|v| v.parse().ok()).unwrap_or(10_000)
}

/// `_DELIVERED_DEDUP_WINDOW`.
const DEDUP_WINDOW: usize = 2048;

const KNOWN_COMMANDS: &[&str] = &["run.start", "input.respond", "agent.getTree", "subscription.subscribe", "subscription.unsubscribe", "subscription.reconnect"];

const MULTITASK_STRATEGIES: &[&str] = &["reject", "rollback", "interrupt", "enqueue"];

const INTERRUPT_SETTLE: Duration = Duration::from_secs(5);
const INTERRUPT_SETTLE_POLL: Duration = Duration::from_millis(50);

const HEARTBEAT: Duration = Duration::from_secs(10);

fn thread_stream_failed() -> Value {
    json!({"type": "error", "id": null, "error": "unknown_error", "message": "Thread event stream failed."})
}

fn is_supported_channel(c: &str) -> bool {
    SUPPORTED_CHANNELS.contains(&c) || (c.starts_with("custom:") && c.len() > "custom:".len())
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or_default()
}

/// `^[0-9a-f]{32}$` (an interrupt id).
fn is_interrupt_id(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// A JSON int that is not a bool (serde keeps them apart already).
fn as_nonneg_int(v: Option<&Value>) -> Option<u64> {
    v.and_then(Value::as_u64)
}

fn str_list(v: &Value) -> Option<Vec<String>> {
    let a = v.as_array()?;
    a.iter().map(|s| s.as_str().map(String::from)).collect()
}

// ------------------------------------------------------------------------------ namespaces

type Ns = Vec<String>;

/// A subscription filter: channels, namespaces, depth.
type Filter = (HashSet<String>, Option<Vec<Ns>>, Option<usize>);

/// A run's retained events at the start of a thread stream: (first id, handle, events, done).
type ReplayGroup = (Option<(i64, i64)>, Arc<crate::runs::RunHandle>, Vec<Arc<SseEvent>>, bool);

fn ns_key(ns: &[String]) -> String {
    ns.join("\0")
}

fn norm_segment(s: &str) -> &str {
    s.split(':').next().unwrap_or(s)
}

/// `is_prefix_match`: literal segments, or the candidate's name before `:` when the prefix
/// segment has no `:`.
fn is_prefix_match(ns: &[String], prefix: &[String]) -> bool {
    if prefix.len() > ns.len() {
        return false;
    }
    prefix.iter().zip(ns).all(|(p, c)| c == p || (!p.contains(':') && norm_segment(c) == p))
}

fn guess_graph_name(ns: &[String]) -> String {
    ns.last().map(|s| norm_segment(s).to_string()).unwrap_or_else(|| "root".into())
}

fn parse_event_name(e: &str) -> (String, Ns) {
    let mut parts = e.split('|');
    let method = parts.next().unwrap_or_default().to_string();
    (method, parts.map(String::from).collect())
}

// ------------------------------------------------------------------------------ event normalizers

/// `to_lifecycle_status`.
fn to_lifecycle_status(s: RunStatus) -> &'static str {
    match s {
        RunStatus::Success => "completed",
        RunStatus::Error => "failed",
        RunStatus::Interrupted => "interrupted",
        _ => "running",
    }
}

/// `normalize_input_requested_data`: `[{interrupt_id, payload?}]` from an interrupt list or a
/// payload carrying `__interrupt__`.
fn normalize_input_requested(v: &Value) -> Vec<Value> {
    let arr: &[Value] = match v {
        Value::Array(a) => a,
        Value::Object(m) => match m.get("__interrupt__") {
            Some(Value::Array(a)) => a,
            _ => &[],
        },
        _ => &[],
    };
    arr.iter()
        .filter_map(|e| {
            let id = e.get("id")?.as_str()?;
            let mut item = Map::new();
            item.insert("interrupt_id".into(), json!(id));
            if let Some(p) = e.get("value") {
                item.insert("payload".into(), p.clone());
            }
            Some(Value::Object(item))
        })
        .collect()
}

/// `strip_interrupts_from_values`.
fn strip_interrupts(v: Value) -> (Vec<Value>, Value) {
    let reqs = normalize_input_requested(&v);
    match v {
        Value::Object(mut m) if m.contains_key("__interrupt__") => {
            m.shift_remove("__interrupt__");
            (reqs, Value::Object(m))
        }
        other => (reqs, other),
    }
}

// ------------------------------------------------------------------------------ state normalizers

const STATE_MESSAGE_TYPES: &[&str] = &["human", "user", "ai", "assistant", "system", "tool", "function", "remove"];
const CONTENT_BLOCK_TYPES: &[&str] = &[
    "text",
    "reasoning",
    "tool_call",
    "tool_call_chunk",
    "invalid_tool_call",
    "server_tool_call",
    "server_tool_call_chunk",
    "server_tool_call_result",
    "image",
    "audio",
    "video",
    "file",
    "non_standard",
];

fn norm_msg_type(v: Option<&Value>) -> Option<String> {
    match v?.as_str()? {
        "assistant" => Some("ai".into()),
        "user" => Some("human".into()),
        s => Some(s.to_string()),
    }
}

fn is_state_message(v: &Value) -> bool {
    v.as_object().and_then(|m| norm_msg_type(m.get("type"))).is_some_and(|t| STATE_MESSAGE_TYPES.contains(&t.as_str()))
}

fn sget<'a>(m: &'a Map<String, Value>, k: &str) -> Option<&'a str> {
    m.get(k).and_then(Value::as_str)
}

fn tool_call_identity(m: &Map<String, Value>) -> (Option<String>, Option<String>) {
    let f = m.get("function").and_then(Value::as_object);
    let id = sget(m, "id").map(String::from);
    let name = sget(m, "name").or_else(|| f.and_then(|f| sget(f, "name"))).map(String::from);
    (id, name)
}

fn tool_call_args(m: &Map<String, Value>) -> Option<Value> {
    if let Some(a) = m.get("args") {
        return Some(a.clone());
    }
    m.get("function").and_then(Value::as_object).and_then(|f| f.get("arguments")).cloned()
}

/// `_normalize_final_tool_call_args`: (valid, args).
fn final_tool_call_args(v: Option<Value>) -> (bool, Value) {
    match v {
        Some(Value::Object(m)) => (true, Value::Object(m)),
        Some(Value::String(s)) if s.is_empty() => (true, json!({})),
        Some(Value::String(s)) => match serde_json::from_str::<Value>(&s) {
            Ok(p) => (true, p),
            Err(_) => (false, Value::String(s)),
        },
        None | Some(Value::Null) => (true, json!({})),
        Some(other) => (true, other),
    }
}

fn audio_block(ak: Option<&Map<String, Value>>) -> Option<Value> {
    let audio = ak?.get("audio")?.as_object()?;
    let data = sget(audio, "data");
    let url = sget(audio, "url");
    if data.is_none() && url.is_none() {
        return None;
    }
    let mime = sget(audio, "mime_type");
    let fmt = match sget(audio, "format") {
        Some(f) => Some(f.to_lowercase()),
        None if mime.is_some() => None,
        None => Some("wav".to_string()),
    };
    let mut r = Map::new();
    r.insert("type".into(), json!("audio"));
    if let Some(id) = sget(audio, "id") {
        r.insert("id".into(), json!(id));
    }
    if let Some(u) = url {
        r.insert("url".into(), json!(u));
    }
    if let Some(d) = data {
        r.insert("data".into(), json!(d));
    }
    let by_fmt = |f: &str| match f {
        "mp3" => Some("audio/mpeg"),
        "wav" | "pcm16" | "pcm" => Some("audio/wav"),
        "opus" => Some("audio/opus"),
        "aac" => Some("audio/aac"),
        "flac" => Some("audio/flac"),
        _ => None,
    };
    if let Some(m) = mime {
        r.insert("mime_type".into(), json!(m));
    } else if let Some(m) = fmt.as_deref().and_then(by_fmt) {
        r.insert("mime_type".into(), json!(m));
    }
    if let Some(t) = sget(audio, "transcript") {
        r.insert("transcript".into(), json!(t));
    }
    Some(Value::Object(r))
}

/// `normalize_event_streaming_content_block`.
fn content_block(v: &Value) -> Option<Value> {
    let m = v.as_object()?;
    let t = sget(m, "type")?;
    if CONTENT_BLOCK_TYPES.contains(&t) {
        return Some(v.clone());
    }
    match t {
        "image_url" => match m.get("image_url") {
            Some(Value::String(u)) => Some(json!({"type": "image", "url": u})),
            Some(Value::Object(i)) => sget(i, "url").map(|u| json!({"type": "image", "url": u})),
            _ => None,
        },
        "input_audio" => {
            let a = m.get("input_audio")?.as_object()?;
            let mut r = Map::new();
            r.insert("type".into(), json!("audio"));
            if let Some(d) = sget(a, "data") {
                r.insert("data".into(), json!(d));
            }
            if let Some(mt) = sget(a, "mime_type") {
                r.insert("mime_type".into(), json!(mt));
            }
            Some(Value::Object(r))
        }
        _ => Some(json!({"type": "non_standard", "value": v})),
    }
}

/// `normalize_event_streaming_message_content`.
fn message_content(content: &Value, ak: Option<&Map<String, Value>>) -> Value {
    match content {
        Value::String(s) => match audio_block(ak) {
            None => content.clone(),
            Some(a) => {
                let mut blocks = Vec::new();
                if !s.is_empty() {
                    blocks.push(json!({"type": "text", "text": s}));
                }
                blocks.push(a);
                Value::Array(blocks)
            }
        },
        Value::Array(items) => {
            let mut blocks: Vec<Value> = Vec::new();
            for e in items {
                if let Value::String(s) = e {
                    blocks.push(json!({"type": "text", "text": s}));
                } else if let Some(b) = content_block(e) {
                    blocks.push(b);
                }
            }
            if let Some(a) = audio_block(ak)
                && !blocks.iter().any(|b| b.get("type").and_then(Value::as_str) == Some("audio"))
            {
                blocks.push(a);
            }
            if blocks.is_empty() { content.clone() } else { Value::Array(blocks) }
        }
        _ => match audio_block(ak) {
            Some(a) => Value::Array(vec![a]),
            None => content.clone(),
        },
    }
}

fn state_invalid_tool_calls(v: &Value) -> Vec<Value> {
    let Some(a) = v.as_array() else { return Vec::new() };
    a.iter()
        .filter_map(Value::as_object)
        .map(|raw| {
            let (id, name) = tool_call_identity(raw);
            let mut e = Map::new();
            e.insert("type".into(), json!("invalid_tool_call"));
            if let Some(id) = id {
                e.insert("id".into(), json!(id));
            }
            if let Some(n) = name {
                e.insert("name".into(), json!(n));
            }
            if let Some(s) = sget(raw, "args") {
                e.insert("args".into(), json!(s));
            }
            e.insert("error".into(), json!(sget(raw, "error").unwrap_or("Malformed args.")));
            Value::Object(e)
        })
        .collect()
}

fn state_tool_calls(v: Option<&Value>) -> (Vec<Value>, Vec<Value>) {
    let (mut calls, mut invalid) = (Vec::new(), Vec::new());
    let Some(a) = v.and_then(Value::as_array) else { return (calls, invalid) };
    for raw in a.iter().filter_map(Value::as_object) {
        let (id, name) = tool_call_identity(raw);
        let raw_args = tool_call_args(raw);
        let raw_str = raw_args.as_ref().and_then(Value::as_str).map(String::from);
        let (valid, args) = final_tool_call_args(raw_args);
        let Some(name) = name else {
            let mut e = Map::new();
            e.insert("type".into(), json!("invalid_tool_call"));
            e.insert("error".into(), json!("Incomplete tool call."));
            if let Some(id) = id {
                e.insert("id".into(), json!(id));
            }
            if let Some(s) = raw_str {
                e.insert("args".into(), json!(s));
            }
            invalid.push(Value::Object(e));
            continue;
        };
        if !valid {
            let mut e = Map::new();
            e.insert("type".into(), json!("invalid_tool_call"));
            e.insert("name".into(), json!(name));
            e.insert("error".into(), json!("Malformed args."));
            if let Some(id) = id {
                e.insert("id".into(), json!(id));
            }
            if let Value::String(s) = &args {
                e.insert("args".into(), json!(s));
            }
            invalid.push(Value::Object(e));
            continue;
        }
        let mut tc = Map::new();
        tc.insert("type".into(), json!("tool_call"));
        tc.insert("name".into(), json!(name));
        tc.insert("args".into(), args);
        if let Some(id) = id {
            tc.insert("id".into(), json!(id));
        }
        calls.push(Value::Object(tc));
    }
    (calls, invalid)
}

/// `_normalize_state_message`.
fn state_message(m: &Map<String, Value>) -> Value {
    let Some(t) = norm_msg_type(m.get("type")) else { return Value::Object(m.clone()) };
    let ak = m.get("additional_kwargs").and_then(Value::as_object);
    let mut out = Map::new();
    out.insert("type".into(), json!(t));
    let empty = json!("");
    out.insert("content".into(), message_content(m.get("content").unwrap_or(&empty), if t == "ai" { ak } else { None }));
    if let Some(id) = sget(m, "id") {
        out.insert("id".into(), json!(id));
    }
    if let Some(n) = sget(m, "name") {
        out.insert("name".into(), json!(n));
    }
    if (t == "ai" || t == "human")
        && let Some(Value::Bool(b)) = m.get("example")
    {
        out.insert("example".into(), json!(b));
    }
    if let Some(Value::Object(rm)) = m.get("response_metadata")
        && !rm.is_empty()
    {
        out.insert("response_metadata".into(), Value::Object(rm.clone()));
    }
    if t == "tool" {
        if let Some(id) = sget(m, "tool_call_id") {
            out.insert("tool_call_id".into(), json!(id));
        }
        if let Some(s @ ("success" | "error")) = sget(m, "status") {
            out.insert("status".into(), json!(s));
        }
        if let Some(a) = m.get("artifact") {
            out.insert("artifact".into(), a.clone());
        }
    }
    if t == "ai" {
        let raw = match m.get("tool_calls") {
            Some(Value::Array(a)) if !a.is_empty() => m.get("tool_calls"),
            _ => ak.and_then(|ak| ak.get("tool_calls")).filter(|v| v.is_array()),
        };
        let (calls, invalid_from_valid) = state_tool_calls(raw);
        let invalid = match m.get("invalid_tool_calls") {
            Some(v @ Value::Array(a)) if !a.is_empty() => state_invalid_tool_calls(v),
            _ => invalid_from_valid,
        };
        if !calls.is_empty() {
            out.insert("tool_calls".into(), Value::Array(calls));
        }
        if !invalid.is_empty() {
            out.insert("invalid_tool_calls".into(), Value::Array(invalid));
        }
    }
    Value::Object(out)
}

/// `normalize_event_streaming_state_payload`: messages in protocol shape, no `__interrupt__`.
fn normalize_state_payload(v: &Value) -> Value {
    match v {
        Value::Array(a) => Value::Array(
            a.iter()
                .map(|x| match x.as_object() {
                    Some(m) if is_state_message(x) => state_message(m),
                    _ => normalize_state_payload(x),
                })
                .collect(),
        ),
        Value::Object(m) => {
            let mut out = Map::new();
            for (k, e) in m {
                if k == "__interrupt__" {
                    continue;
                }
                if k == "messages"
                    && let Value::Array(items) = e
                {
                    let n = items
                        .iter()
                        .map(|x| match x.as_object() {
                            Some(mm) if is_state_message(x) => state_message(mm),
                            _ => x.clone(),
                        })
                        .collect();
                    out.insert(k.clone(), Value::Array(n));
                    continue;
                }
                out.insert(k.clone(), normalize_state_payload(e));
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

// ------------------------------------------------------------------------------ subscriptions

/// `Subscription`.
#[derive(Clone, Debug)]
struct Sub {
    id: String,
    channels: HashSet<String>,
    namespaces: Option<Vec<Ns>>,
    depth: Option<usize>,
    active: bool,
}

impl Sub {
    /// `_matches_subscription`.
    fn matches(&self, ev: &Value) -> bool {
        let raw = ev.get("method").and_then(Value::as_str).unwrap_or_default();
        let channel = if raw == "input.requested" { "input" } else { raw };
        if !is_supported_channel(channel) {
            return false;
        }
        if channel == "custom" {
            if !self.channels.contains("custom") {
                let name = ev.pointer("/params/data/name").and_then(Value::as_str);
                match name {
                    Some(n) if self.channels.contains(&format!("custom:{n}")) => {}
                    _ => return false,
                }
            }
        } else if !self.channels.contains(channel) {
            return false;
        }
        let ns: Ns = ev.pointer("/params/namespace").and_then(str_list).unwrap_or_default();
        match &self.namespaces {
            None => true,
            Some(list) if list.is_empty() => true,
            Some(list) => list.iter().any(|p| is_prefix_match(&ns, p) && self.depth.is_none_or(|d| ns.len() - p.len() <= d)),
        }
    }
}

/// The filter shared by `subscription.subscribe` / `subscription.reconnect`: channels (an error
/// message on failure), namespaces, depth.
fn parse_filter(params: &Map<String, Value>, what: &str) -> Result<Filter, String> {
    let raw = match params.get("channels") {
        Some(Value::Array(a)) if !a.is_empty() => a,
        _ => return Err(format!("{what} requires a non-empty channels array.")),
    };
    let channels: Vec<String> = raw.iter().filter_map(Value::as_str).filter(|c| is_supported_channel(c)).map(String::from).collect();
    if channels.len() != raw.len() {
        return Err(format!("{what} received an unsupported channel."));
    }
    let namespaces = params.get("namespaces").and_then(|v| v.as_array()?.iter().map(str_list).collect::<Option<Vec<Ns>>>());
    let depth = as_nonneg_int(params.get("depth")).map(|d| d as usize);
    Ok((channels.into_iter().collect(), namespaces, depth))
}

fn params_of(cmd: &Value) -> Map<String, Value> {
    cmd.get("params").and_then(Value::as_object).cloned().unwrap_or_default()
}

fn cmd_id(cmd: &Value) -> Value {
    cmd.get("id").cloned().unwrap_or(Value::Null)
}

fn error_resp(id: Value, code: &str, message: impl Into<String>, meta: Option<&Value>) -> Value {
    let mut m = Map::new();
    m.insert("type".into(), json!("error"));
    m.insert("id".into(), id);
    m.insert("error".into(), json!(code));
    m.insert("message".into(), json!(message.into()));
    if let Some(meta) = meta {
        m.insert("meta".into(), meta.clone());
    }
    Value::Object(m)
}

fn success_resp(id: Value, result: Value, meta: Option<&Value>) -> Value {
    let mut m = Map::new();
    m.insert("type".into(), json!("success"));
    m.insert("id".into(), id);
    m.insert("result".into(), result);
    if let Some(meta) = meta {
        m.insert("meta".into(), meta.clone());
    }
    Value::Object(m)
}

// ------------------------------------------------------------------------------ session

/// `NamespaceInfo`.
#[derive(Clone, Debug)]
struct NsInfo {
    ns: Ns,
    status: String,
    graph_name: String,
}

/// `EventStreamingSession`: one run's events as protocol events.
struct Session {
    run_id: String,
    assistant_id: String,
    root_graph_name: String,
    subs: IndexMap<String, Sub>,
    namespaces: IndexMap<String, NsInfo>,
    wire_started: HashSet<String>,
    buffer: VecDeque<Value>,
    max_buffer: usize,
    next_seq: u64,
    terminal_emitted: bool,
    pending_interrupts: IndexMap<String, Ns>,
    stream_id_counts: HashMap<String, usize>,
    /// The source event being normalized: its stream id and how many envelopes it minted.
    cur_sid: Option<String>,
    cur_count: usize,
    // `LifecycleTransformer` (`_TasksLifecycleBase`) over the run's `tasks` events
    lt_seen: HashSet<Ns>,
    lt_open: Vec<(Ns, String)>,
    lt_agent_names: HashMap<Ns, Option<String>>,
    lt_tool_calls: HashMap<String, String>,
    /// Events delivered to the transport (at most once each).
    out: Vec<Value>,
}

/// `_synth_event_id`.
fn synth_id(run_id: &str, parts: &[&str]) -> String {
    format!("synth:{run_id}:{}", parts.join("|"))
}

impl Session {
    fn new(run: &Run, max_buffer: usize) -> Self {
        let root = run
            .kwargs
            .pointer("/config/configurable/graph_id")
            .and_then(Value::as_str)
            .map(String::from)
            .unwrap_or_else(|| run.assistant_id.clone());
        Session {
            run_id: run.run_id.clone(),
            assistant_id: run.assistant_id.clone(),
            root_graph_name: root,
            subs: IndexMap::new(),
            namespaces: IndexMap::new(),
            wire_started: HashSet::new(),
            buffer: VecDeque::new(),
            max_buffer,
            next_seq: 0,
            terminal_emitted: false,
            pending_interrupts: IndexMap::new(),
            stream_id_counts: HashMap::new(),
            cur_sid: None,
            cur_count: 0,
            lt_seen: HashSet::new(),
            lt_open: Vec::new(),
            lt_agent_names: HashMap::new(),
            lt_tool_calls: HashMap::new(),
            out: Vec::new(),
        }
    }

    /// `start`: the root `lifecycle: running`.
    fn start(&mut self) {
        let root = self.root_graph_name.clone();
        self.set_ns_info(&[], "running", Some(&root));
        let id = synth_id(&self.run_id, &["lc", "", "running"]);
        let ev = self.create_event("lifecycle", &[], json!({"event": "running", "graph_name": root}), None, Some(id));
        self.push(ev);
    }

    // -------------------------------------------------------------------- source events

    /// `_handle_source_event` for one of the run's events.
    fn ingest(&mut self, ev: &SseEvent) {
        let (method, ns) = parse_event_name(&ev.event);
        match method.as_str() {
            "metadata" => return,
            "error" => return self.on_error(&ev.data),
            _ => {}
        }
        self.cur_count = self.stream_id_counts.get(&ev.id).copied().unwrap_or(0);
        self.cur_sid = Some(ev.id.clone());
        match method.as_str() {
            "values" => self.on_values(&ns, ev.data.clone()),
            "tasks" => self.on_tasks(&ns, &ev.data),
            // not part of a v3 run without stream transformers (see the module docs)
            _ => {}
        }
        self.stream_id_counts.insert(ev.id.clone(), self.cur_count);
        self.cur_sid = None;
    }

    fn on_error(&mut self, data: &Value) {
        self.terminal_emitted = true;
        let kind = data.get("error").and_then(Value::as_str);
        if kind == Some("UserRollback") {
            return;
        }
        let root = self.root_graph_name.clone();
        if kind == Some("UserInterrupt") {
            self.emit_ns_lifecycle(&[], "interrupted", Some(&root), None, None);
            return;
        }
        let msg = match data {
            Value::Object(m) => m.get("message").map(|v| v.as_str().map(String::from).unwrap_or_else(|| v.to_string())).unwrap_or_else(|| data.to_string()),
            Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        // `LifecycleTransformer.fail`: the subgraphs still open end with the run
        for (ns, _) in std::mem::take(&mut self.lt_open) {
            self.handle_lifecycle(&[], lifecycle_terminal(&ns, "failed", Some(msg.clone())));
        }
        self.emit_ns_lifecycle(&[], "failed", Some(&root), Some(msg), None);
    }

    /// A `values` event (`ValuesTransformer` output through `_handle_normalized_event`).
    fn on_values(&mut self, ns: &[String], data: Value) {
        if !ns.is_empty() {
            self.register_namespaces(ns);
        }
        let (reqs, cleaned) = strip_interrupts(data);
        if !reqs.is_empty() {
            self.emit_input_requested(ns, reqs);
        }
        let ev = self.create_event("values", ns, cleaned, None, None);
        self.push(ev);
    }

    /// A `tasks` event: `LifecycleTransformer` (subgraph `started` when its first task starts,
    /// terminal when the parent task finishes); the event itself is not forwarded.
    fn on_tasks(&mut self, ns: &[String], data: &Value) {
        if data.get("result").is_some() {
            for (child, status, error) in self.lt_on_result(ns, data) {
                self.handle_lifecycle(&[], lifecycle_terminal(&child, status, error));
            }
            return;
        }
        let Some((graph_name, trigger, cause)) = self.lt_on_start(ns, data) else { return };
        let Some(trigger) = trigger else { return };
        let mut p = Map::new();
        p.insert("event".into(), json!("started"));
        p.insert("namespace".into(), json!(ns));
        if let Some(g) = graph_name {
            p.insert("graph_name".into(), json!(g));
        }
        p.insert("trigger_call_id".into(), json!(trigger));
        if let Some(c) = cause {
            p.insert("cause".into(), c);
        }
        self.handle_lifecycle(&[], Value::Object(p));
    }

    /// `_TasksLifecycleBase.on_start` (scope: the root, so every subgraph is tracked):
    /// (graph name, trigger task id, cause) of a namespace announced for the first time.
    #[allow(clippy::type_complexity)]
    fn lt_on_start(&mut self, ns: &[String], data: &Value) -> Option<(Option<String>, Option<String>, Option<Value>)> {
        self.lt_agent_names.entry(ns.to_vec()).or_insert_with(|| data.pointer("/metadata/lc_agent_name").and_then(Value::as_str).map(String::from));
        if let Some(tid) = data.get("id").and_then(Value::as_str) {
            let tc = match &data["input"] {
                Value::Object(m) => m.get("tool_call").and_then(|t| t["id"].as_str()).map(String::from),
                Value::Array(a) => a.iter().find_map(|t| t["id"].as_str().map(String::from)),
                _ => None,
            };
            if let Some(tc) = tc {
                self.lt_tool_calls.insert(tid.to_string(), tc);
            }
        }
        if ns.is_empty() || self.lt_seen.contains(ns) {
            return None;
        }
        self.lt_seen.insert(ns.to_vec());
        let last = ns.last().map(String::as_str).unwrap_or_default();
        let (parsed, trigger) = match last.split_once(':') {
            Some((n, t)) => (n.to_string(), Some(t.to_string())),
            None => (last.to_string(), None),
        };
        let child_lc = data.pointer("/metadata/lc_agent_name").and_then(Value::as_str).map(String::from);
        let is_subagent = child_lc.is_some();
        let graph_name = if is_subagent { child_lc } else { (!parsed.is_empty()).then_some(parsed) };
        let cause = match (&trigger, is_subagent) {
            (Some(t), true) => self.lt_tool_calls.get(t).map(|tc| json!({"type": "toolCall", "tool_call_id": tc})),
            _ => None,
        };
        if let Some(t) = &trigger {
            self.lt_open.push((ns.to_vec(), t.clone()));
        }
        Some((graph_name, trigger, cause))
    }

    /// `_TasksLifecycleBase.on_result`: the tracked children a finished task closes.
    fn lt_on_result(&mut self, ns: &[String], data: &Value) -> Vec<(Ns, &'static str, Option<String>)> {
        let Some(rid) = data.get("id").and_then(Value::as_str) else { return Vec::new() };
        let (status, error) = terminal_from_result(data);
        let mut out = Vec::new();
        self.lt_open.retain(|(child, parent)| {
            if child.len() == ns.len() + 1 && child[..ns.len()] == *ns && parent == rid {
                out.push((child.clone(), status, error.clone()));
                false
            } else {
                true
            }
        });
        out
    }

    /// `LifecycleTransformer.finalize`: subgraphs still open complete with the run.
    fn lt_finalize(&mut self) {
        for (ns, _) in std::mem::take(&mut self.lt_open) {
            self.handle_lifecycle(&[], lifecycle_terminal(&ns, "completed", None));
        }
    }

    // -------------------------------------------------------------------- lifecycle

    /// `_handle_lifecycle_event`.
    fn handle_lifecycle(&mut self, params_ns: &[String], data: Value) {
        let Some(event) = data.get("event").and_then(Value::as_str).map(String::from) else {
            if !params_ns.is_empty() {
                self.register_namespaces(params_ns);
            }
            return;
        };
        let mut ns: Ns = params_ns.to_vec();
        if let Some(d) = data.get("namespace").and_then(str_list)
            && d.len() > ns.len()
        {
            ns = d;
        }
        if ns.is_empty() {
            return;
        }
        match event.as_str() {
            "started" => self.emit_ns_started(&ns, data),
            "running" | "completed" | "failed" | "interrupted" => {
                let gn = data.get("graph_name").and_then(Value::as_str).map(String::from);
                let err = data.get("error").and_then(Value::as_str).map(String::from);
                let cause = data.get("cause").filter(|c| c.is_object()).cloned();
                self.emit_ns_lifecycle(&ns, &event, gn.as_deref(), err, cause);
            }
            _ => self.register_namespaces(&ns),
        }
    }

    /// `_register_namespaces`: every prefix tracked as `started` (no wire event).
    fn register_namespaces(&mut self, ns: &[String]) {
        for len in 1..=ns.len() {
            let part = &ns[..len];
            let info = self.namespaces.get(&ns_key(part));
            if info.is_some_and(|i| i.status == "started") {
                continue;
            }
            let gn = info.map(|i| i.graph_name.clone()).unwrap_or_else(|| guess_graph_name(part));
            self.set_ns_info(part, "started", Some(&gn));
        }
    }

    /// `_emit_namespace_started`: the upstream `lifecycle.started` payload, once per namespace.
    fn emit_ns_started(&mut self, ns: &[String], data: Value) {
        let key = ns_key(ns);
        if !self.wire_started.insert(key) {
            return;
        }
        let gn = data.get("graph_name").and_then(Value::as_str).map(String::from);
        self.set_ns_info(ns, "started", gn.as_deref());
        let ev = self.create_event("lifecycle", ns, data, None, None);
        self.push(ev);
    }

    fn set_ns_info(&mut self, ns: &[String], status: &str, graph_name: Option<&str>) {
        let key = ns_key(ns);
        let existing = self.namespaces.get(&key).map(|i| i.graph_name.clone());
        let gn = graph_name
            .map(String::from)
            .or(existing)
            .unwrap_or_else(|| if ns.is_empty() { self.root_graph_name.clone() } else { guess_graph_name(ns) });
        self.namespaces.insert(key, NsInfo { ns: ns.to_vec(), status: status.into(), graph_name: gn });
    }

    /// `_emit_namespace_lifecycle`.
    fn emit_ns_lifecycle(&mut self, ns: &[String], status: &str, graph_name: Option<&str>, error: Option<String>, cause: Option<Value>) {
        let key = ns_key(ns);
        if !ns.is_empty() && !self.namespaces.contains_key(&key) {
            self.register_namespaces(ns);
        }
        let current = self.namespaces.get(&key).cloned();
        let gn = graph_name
            .map(String::from)
            .or_else(|| current.as_ref().map(|c| c.graph_name.clone()))
            .unwrap_or_else(|| if ns.is_empty() { self.root_graph_name.clone() } else { guess_graph_name(ns) });
        if let Some(c) = &current
            && c.status == status
            && c.graph_name == gn
            && error.is_none()
            && cause.is_none()
        {
            return;
        }
        self.set_ns_info(ns, status, Some(&gn));
        let mut d = Map::new();
        d.insert("event".into(), json!(status));
        d.insert("graph_name".into(), json!(gn));
        if let Some(e) = error {
            d.insert("error".into(), json!(e));
        }
        if let Some(c) = cause {
            d.insert("cause".into(), c);
        }
        let id = synth_id(&self.run_id, &["lc", &key, status]);
        let ev = self.create_event("lifecycle", ns, Value::Object(d), None, Some(id));
        self.push(ev);
    }

    /// `_complete_stale_namespaces`: open namespaces `current` is not inside, deepest first.
    fn complete_stale(&mut self, current: &[String]) {
        let mut stale: Vec<NsInfo> = self.namespaces.values().filter(|i| i.status == "started" && !i.ns.is_empty() && !is_prefix_match(current, &i.ns)).cloned().collect();
        stale.sort_by_key(|i| std::cmp::Reverse(i.ns.len()));
        for info in stale {
            let still = self.namespaces.get(&ns_key(&info.ns)).is_some_and(|i| i.status == "started");
            if still {
                self.emit_ns_lifecycle(&info.ns, "completed", Some(&info.graph_name), None, None);
            }
        }
    }

    /// `_emit_terminal_lifecycle` with the run's resolved status.
    fn terminal(&mut self, status: &str) {
        if self.terminal_emitted || status == "running" {
            return;
        }
        self.terminal_emitted = true;
        self.complete_stale(&[]);
        let root = self.root_graph_name.clone();
        self.emit_ns_lifecycle(&[], status, Some(&root), None, None);
    }

    /// `_emit_input_requested_events`: one `input.requested` per new interrupt; the root is then
    /// `interrupted`.
    fn emit_input_requested(&mut self, ns: &[String], reqs: Vec<Value>) {
        let key = ns_key(ns);
        let mut any = false;
        for r in reqs {
            let Some(iid) = r.get("interrupt_id").and_then(Value::as_str).filter(|s| !s.is_empty()).map(String::from) else { continue };
            if self.pending_interrupts.contains_key(&iid) {
                continue;
            }
            self.pending_interrupts.insert(iid.clone(), ns.to_vec());
            let id = synth_id(&self.run_id, &["input", &key, &iid]);
            let ev = self.create_event("input", ns, r, None, Some(id));
            self.push(ev);
            any = true;
        }
        if any {
            let root = self.root_graph_name.clone();
            self.emit_ns_lifecycle(&[], "interrupted", Some(&root), None, None);
            self.terminal_emitted = true;
        }
    }

    // -------------------------------------------------------------------- envelopes

    /// `_create_event`: the one place the wire envelope is shaped.
    fn create_event(&mut self, method: &str, ns: &[String], data: Value, node: Option<&str>, event_id: Option<String>) -> Value {
        self.next_seq += 1;
        let (method, data) = match method.strip_prefix("custom:") {
            Some(name) if !name.is_empty() => ("custom".to_string(), json!({"name": name, "payload": data})),
            _ => (method.to_string(), data),
        };
        let wire_method = if method == "input" { "input.requested".to_string() } else { method.clone() };
        let data = if method == "values" || method == "updates" { normalize_state_payload(&data) } else { data };
        let mut params = Map::new();
        params.insert("namespace".into(), json!(ns));
        params.insert("timestamp".into(), json!(now_ms()));
        params.insert("data".into(), data);
        if let Some(n) = node {
            params.insert("node".into(), json!(n));
        }
        let id = event_id.unwrap_or_else(|| self.assign_event_id());
        let mut e = Map::new();
        e.insert("type".into(), json!("event"));
        e.insert("event_id".into(), json!(id));
        e.insert("seq".into(), json!(self.next_seq));
        e.insert("method".into(), json!(wire_method));
        e.insert("params".into(), Value::Object(params));
        Value::Object(e)
    }

    /// `_assign_event_id`: the source event's stream id, then `{id}.{n}`.
    fn assign_event_id(&mut self) -> String {
        match &self.cur_sid {
            Some(sid) => {
                let n = self.cur_count;
                self.cur_count += 1;
                if n == 0 { sid.clone() } else { format!("{sid}.{n}") }
            }
            None => synth_id(&self.run_id, &[&self.next_seq.to_string()]),
        }
    }

    /// `_push_event`: buffer (for replays), deliver once if any subscription matches.
    fn push(&mut self, ev: Value) {
        if self.max_buffer > 0 {
            self.buffer.push_back(ev.clone());
            while self.buffer.len() > self.max_buffer {
                self.buffer.pop_front();
            }
        }
        if self.subs.values().any(|s| s.active && s.matches(&ev)) {
            self.out.push(ev);
        }
    }

    /// `install_subscription_with_replay`: the buffered matching events after `since`, then
    /// live. `Err(min_available_seq)` when `since` is behind the buffer (`ResumeGap`).
    fn install_with_replay(&mut self, mut sub: Sub, since: Option<u64>) -> Result<usize, u64> {
        if let (Some(s), Some(first)) = (since, self.buffer.front()) {
            let min = first.get("seq").and_then(Value::as_u64).unwrap_or(0);
            if s + 1 < min {
                return Err(min);
            }
        }
        let cursor = since.unwrap_or(0);
        let replay: Vec<Value> = self
            .buffer
            .iter()
            .filter(|e| e.get("seq").and_then(Value::as_u64).is_some_and(|q| q > cursor && q <= self.next_seq) && sub.matches(e))
            .cloned()
            .collect();
        let n = replay.len();
        self.out.extend(replay);
        sub.active = true;
        self.subs.insert(sub.id.clone(), sub);
        Ok(n)
    }

    /// `handle_event_streaming_command`.
    fn handle_command(&mut self, cmd: &Value, meta: &Value) -> Value {
        let id = cmd_id(cmd);
        let params = params_of(cmd);
        match cmd.get("method").and_then(Value::as_str).unwrap_or_default() {
            "subscription.subscribe" => match parse_filter(&params, "subscription.subscribe") {
                Err(m) => error_resp(id, "invalid_argument", m, Some(meta)),
                Ok((channels, namespaces, depth)) => {
                    let sub = Sub { id: uuid::Uuid::new_v4().to_string(), channels, namespaces, depth, active: false };
                    let sid = sub.id.clone();
                    let n = self.install_with_replay(sub, None).unwrap_or(0);
                    success_resp(id, json!({"subscription_id": sid, "replayed_events": n}), Some(meta))
                }
            },
            "subscription.unsubscribe" => match params.get("subscription_id").and_then(Value::as_str) {
                None => error_resp(id, "invalid_argument", "subscription.unsubscribe requires a subscription_id.", Some(meta)),
                Some(s) if self.subs.shift_remove(s).is_none() => error_resp(id, "no_such_subscription", format!("Unknown subscription: {s}"), Some(meta)),
                Some(_) => success_resp(id, json!({}), Some(meta)),
            },
            "agent.getTree" => success_resp(id, json!({"tree": self.tree(&[])}), Some(meta)),
            "subscription.reconnect" => {
                let (channels, namespaces, depth) = match parse_filter(&params, "subscription.reconnect") {
                    Ok(f) => f,
                    Err(m) => return error_resp(id, "invalid_argument", m, Some(meta)),
                };
                let Some(since) = as_nonneg_int(params.get("since")) else {
                    return error_resp(id, "invalid_argument", "subscription.reconnect requires a non-negative integer since.", Some(meta));
                };
                let sid = params.get("subscription_id").and_then(Value::as_str).filter(|s| !s.is_empty()).map(String::from).unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
                let sub = Sub { id: sid.clone(), channels, namespaces, depth, active: false };
                match self.install_with_replay(sub, Some(since)) {
                    Ok(n) => success_resp(id, json!({"subscription_id": sid, "replayed_events": n}), Some(meta)),
                    Err(min) => {
                        let mut r = error_resp(id, "resume_gap", format!("resume gap: since={since} is older than min_available_seq={min}"), Some(meta));
                        r["since"] = json!(since);
                        r["min_available_seq"] = json!(min);
                        r
                    }
                }
            }
            m => error_resp(id, "unknown_command", format!("Unknown protocol command: {m}"), Some(meta)),
        }
    }

    /// `_build_tree`.
    fn tree(&self, ns: &[String]) -> Value {
        let current = self.namespaces.get(&ns_key(ns)).cloned().unwrap_or_else(|| NsInfo {
            ns: ns.to_vec(),
            status: "started".into(),
            graph_name: if ns.is_empty() { self.root_graph_name.clone() } else { guess_graph_name(ns) },
        });
        let mut children: Vec<&NsInfo> = self.namespaces.values().filter(|i| i.ns.len() == ns.len() + 1 && is_prefix_match(&i.ns, ns)).collect();
        children.sort_by(|a, b| a.ns.cmp(&b.ns));
        let mut r = Map::new();
        r.insert("namespace".into(), json!(current.ns));
        r.insert("status".into(), json!(current.status));
        r.insert("graph_name".into(), json!(current.graph_name));
        if !children.is_empty() {
            r.insert("children".into(), Value::Array(children.iter().map(|c| self.tree(&c.ns)).collect()));
        }
        Value::Object(r)
    }
}

/// `_terminal_from_result`.
fn terminal_from_result(data: &Value) -> (&'static str, Option<String>) {
    if data["interrupts"].as_array().is_some_and(|a| !a.is_empty()) {
        return ("interrupted", None);
    }
    match &data["error"] {
        Value::Null => ("completed", None),
        Value::String(s) if s.is_empty() => ("completed", None),
        Value::String(s) => ("failed", Some(quantum_agent::stream::error_str_from_repr(s))),
        other => ("failed", Some(other.to_string())),
    }
}

fn lifecycle_terminal(ns: &[String], status: &str, error: Option<String>) -> Value {
    let mut p = Map::new();
    p.insert("event".into(), json!(status));
    p.insert("namespace".into(), json!(ns));
    if let Some(e) = error {
        p.insert("error".into(), json!(e));
    }
    Value::Object(p)
}

// ------------------------------------------------------------------------------ thread source

/// What the thread-stream reader hands a connection: a run's event, a run's end, or the end
/// of the thread stream itself (a failure: a thread stream has no natural end).
enum Source {
    Event { run_id: String, ev: Arc<SseEvent> },
    RunDone { run_id: String },
    Ended,
}

/// `join_event_streaming(thread_id, stream_modes=["run_modes", "lifecycle"], last_event_id="-")`:
/// the retained events of the thread's runs from the beginning (each finished run followed by
/// its end), then live events and run completions, until the receiver goes away.
async fn feed_thread(app: App, thread_id: String, tx: mpsc::UnboundedSender<Source>) {
    use futures::StreamExt;
    // subscribe before replaying, so nothing falls between the two
    let mut rx = app.runs.subscribe_thread(&thread_id).await;
    let mut groups: Vec<ReplayGroup> = app
        .runs
        .thread_handles(&thread_id)
        .into_iter()
        .map(|h| {
            let done = h.is_done();
            let evs = h.events_after(crate::runs::START);
            (evs.first().and_then(|e| id_key(&e.id)), h, evs, done)
        })
        .collect();
    groups.sort_by_key(|(k, _, _, _)| k.unwrap_or((i64::MAX, i64::MAX)));
    let mut replay_max: Option<(i64, i64)> = None;
    // a run still going at the snapshot ends when its handle finishes (its `run_done` may
    // have been published before the subscription)
    let mut pending = futures::stream::FuturesUnordered::new();
    for (_, h, evs, done) in groups {
        for e in evs {
            replay_max = replay_max.max(id_key(&e.id));
            if tx.send(Source::Event { run_id: h.run_id.clone(), ev: e }).is_err() {
                return;
            }
        }
        if done {
            if tx.send(Source::RunDone { run_id: h.run_id.clone() }).is_err() {
                return;
            }
        } else {
            pending.push(async move {
                h.wait_output().await;
                h.run_id.clone()
            });
        }
    }
    loop {
        tokio::select! {
            biased;
            _ = tx.closed() => return,
            r = rx.recv() => match r {
                Ok(te) => {
                    let item = match &te.run_id {
                        Some(run_id) => {
                            if replay_max.is_some_and(|m| id_key(&te.ev.id).is_some_and(|k| k <= m)) {
                                continue;
                            }
                            Source::Event { run_id: run_id.clone(), ev: te.ev.clone() }
                        }
                        None if te.ev.event == "metadata" && te.ev.data.get("status").and_then(Value::as_str) == Some("run_done") => {
                            match te.ev.data.get("run_id").and_then(Value::as_str) {
                                Some(r) => Source::RunDone { run_id: r.to_string() },
                                None => continue,
                            }
                        }
                        None => continue,
                    };
                    if tx.send(item).is_err() {
                        return;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                    tracing::warn!(skipped = n, thread_id = %thread_id, "event streaming: thread stream subscriber lagged");
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                    tracing::warn!(thread_id = %thread_id, "event streaming: thread stream ended unexpectedly");
                    let _ = tx.send(Source::Ended);
                    return;
                }
            },
            Some(run_id) = pending.next(), if !pending.is_empty() => {
                if tx.send(Source::RunDone { run_id }).is_err() {
                    return;
                }
            }
        }
    }
}

// ------------------------------------------------------------------------------ manager

/// `ThreadRunManager`: one connection's (or one command's) view of a thread.
struct Manager {
    app: App,
    who: ReqAuth,
    headers: Map<String, Value>,
    thread_id: String,
    replay_buffer: bool,
    session: Option<Session>,
    current_run_id: Option<String>,
    pending: IndexMap<String, Sub>,
    seq: u64,
    /// Runs whose end was handled (late duplicates of their events are dropped).
    completed: HashSet<String>,
    out: Vec<Value>,
}

impl Manager {
    fn new(app: App, who: ReqAuth, headers: Map<String, Value>, thread_id: String, replay_buffer: bool) -> Self {
        Manager { app, who, headers, thread_id, replay_buffer, session: None, current_run_id: None, pending: IndexMap::new(), seq: 0, completed: HashSet::new(), out: Vec::new() }
    }

    /// Move the session's delivered events out (`_make_send`: `_seq` follows them).
    fn pump(&mut self) {
        if let Some(s) = &mut self.session {
            for e in s.out.drain(..) {
                if let Some(q) = e.get("seq").and_then(Value::as_u64) {
                    self.seq = self.seq.max(q);
                }
                self.out.push(e);
            }
        }
    }

    fn take_out(&mut self) -> Vec<Value> {
        self.pump();
        std::mem::take(&mut self.out)
    }

    fn meta(&mut self) -> Value {
        self.pump();
        json!({"applied_through_seq": self.seq})
    }

    /// `install_subscription` (the SSE filter): on this and every later run session.
    fn install_subscription(&mut self, mut sub: Sub) {
        sub.active = true;
        if let Some(s) = &mut self.session {
            s.subs.insert(sub.id.clone(), sub.clone());
        }
        self.pending.insert(sub.id.clone(), sub);
    }

    /// `_ensure_run_session_for_id`.
    async fn ensure_session_for(&mut self, run_id: &str) -> bool {
        if self.session.is_some() && self.current_run_id.as_deref() == Some(run_id) {
            return true;
        }
        let Some(run) = self.app.meta.run_get(run_id).await.ok().flatten().filter(|r| r.thread_id == self.thread_id) else { return false };
        self.pump();
        let (old_subs, carry) = match &self.session {
            Some(s) => (s.subs.values().cloned().collect::<Vec<_>>(), s.next_seq),
            None => (Vec::new(), 0),
        };
        let mut s = Session::new(&run, if self.replay_buffer { max_buffer_size() } else { 0 });
        s.next_seq = carry;
        for mut sub in old_subs.into_iter().chain(self.pending.drain(..).map(|(_, v)| v)) {
            sub.active = true;
            s.subs.insert(sub.id.clone(), sub);
        }
        s.start();
        self.session = Some(s);
        self.current_run_id = Some(run_id.to_string());
        true
    }

    async fn on_source(&mut self, src: Source) {
        match src {
            Source::Event { run_id, ev } => {
                if self.completed.contains(&run_id) || !self.ensure_session_for(&run_id).await {
                    return;
                }
                if let Some(s) = &mut self.session {
                    s.ingest(&ev);
                }
            }
            Source::RunDone { run_id } => {
                if !self.completed.insert(run_id.clone()) || !self.ensure_session_for(&run_id).await {
                    return;
                }
                if let Some(s) = &mut self.session {
                    s.lt_finalize();
                }
                if self.session.as_ref().is_some_and(|s| s.terminal_emitted) {
                    return;
                }
                let status = self.terminal_status(&run_id).await;
                if let Some(s) = &mut self.session {
                    match status {
                        None => s.terminal_emitted = true,
                        Some(st) => s.terminal(st),
                    }
                }
            }
            Source::Ended => {}
        }
        self.pump();
    }

    /// `_resolve_effective_status` of the run (`None`: the run is gone): a successful run whose
    /// thread waits on interrupts is `interrupted`.
    async fn terminal_status(&self, run_id: &str) -> Option<&'static str> {
        let run = self.app.meta.run_get(run_id).await.ok()??;
        let status = to_lifecycle_status(run.status);
        if status != "completed" {
            return Some(status);
        }
        let waiting = self.app.meta.thread_get(&self.thread_id).await.ok().flatten().and_then(|t| t.interrupts).is_some_and(|i| interrupt_ids(&i).next().is_some());
        Some(if waiting { "interrupted" } else { status })
    }

    // -------------------------------------------------------------------- commands

    /// `handle_command`.
    async fn handle_command(&mut self, cmd: &Value) -> Value {
        let method = cmd.get("method").and_then(Value::as_str).unwrap_or_default().to_string();
        let id = cmd_id(cmd);
        if !KNOWN_COMMANDS.contains(&method.as_str()) {
            return error_resp(id, "unknown_command", format!("Unknown protocol command: {method}"), None);
        }
        let r = match method.as_str() {
            "run.start" => self.run_start(cmd).await,
            "input.respond" => self.input_respond(cmd).await,
            _ if self.session.is_none() => match method.as_str() {
                "subscription.subscribe" => self.buffer_subscribe(cmd),
                "subscription.unsubscribe" => self.buffer_unsubscribe(cmd),
                _ => error_resp(id, "no_such_run", "No active run is bound to this thread.", None),
            },
            _ => {
                let meta = self.meta();
                let s = self.session.as_mut().expect("session");
                s.handle_command(cmd, &meta)
            }
        };
        self.pump();
        r
    }

    fn buffer_subscribe(&mut self, cmd: &Value) -> Value {
        let id = cmd_id(cmd);
        match parse_filter(&params_of(cmd), "subscription.subscribe") {
            Err(m) => error_resp(id, "invalid_argument", m, None),
            Ok((channels, namespaces, depth)) => {
                let sub = Sub { id: uuid::Uuid::new_v4().to_string(), channels, namespaces, depth, active: true };
                let sid = sub.id.clone();
                self.pending.insert(sid.clone(), sub);
                let id = if id.is_i64() { id } else { json!(0) };
                let meta = self.meta();
                success_resp(id, json!({"subscription_id": sid, "replayed_events": 0}), Some(&meta))
            }
        }
    }

    fn buffer_unsubscribe(&mut self, cmd: &Value) -> Value {
        let id = cmd_id(cmd);
        match params_of(cmd).get("subscription_id").and_then(Value::as_str) {
            None => error_resp(id, "invalid_argument", "subscription.unsubscribe requires a subscription_id.", None),
            Some(s) if self.pending.shift_remove(s).is_none() => error_resp(id, "no_such_subscription", format!("Unknown subscription: {s}"), None),
            Some(_) => {
                let id = if id.is_i64() { id } else { json!(0) };
                let meta = self.meta();
                success_resp(id, json!({}), Some(&meta))
            }
        }
    }

    async fn run_start(&mut self, cmd: &Value) -> Value {
        let id = cmd_id(cmd);
        let params = params_of(cmd);
        let Some(assistant_id) = params.get("assistant_id").and_then(Value::as_str).filter(|a| !a.is_empty()).map(String::from) else {
            return error_resp(id, "invalid_argument", "run.start requires an assistant_id.", None);
        };
        if let Err(m) = checkpoint_id_of(&params).and_then(|c| match c {
            Some(c) if uuid::Uuid::parse_str(&c).is_err() => Err(format!("Invalid config.configurable.checkpoint_id: {}.", py_repr(&c))),
            _ => Ok(()),
        }) {
            return error_resp(id, "invalid_argument", m, None);
        }
        if let Err(m) = validate_langsmith_tracer(&params) {
            return error_resp(id, "invalid_argument", m, None);
        }
        let run = match self.create_or_resume(&assistant_id, params).await {
            Ok(r) => r,
            Err((code, m)) => return error_resp(id, code, m, None),
        };
        let id = if id.is_null() { json!(0) } else { id };
        let meta = self.meta();
        success_resp(id, json!({"run_id": run.run_id}), Some(&meta))
    }

    async fn input_respond(&mut self, cmd: &Value) -> Value {
        let id = cmd_id(cmd);
        let params = params_of(cmd);
        let entries = match respond_entries(&params) {
            Ok(e) => e,
            Err(m) => return error_resp(id, "invalid_argument", m, None),
        };
        let mut thread_ids: Option<Option<HashSet<String>>> = None;
        for (iid, ns, _) in &entries {
            if let Some(pending_ns) = self.session.as_ref().and_then(|s| s.pending_interrupts.get(iid)) {
                if pending_ns != ns {
                    return error_resp(id, "no_such_interrupt", "Interrupt namespace does not match the pending interrupt.", None);
                }
                continue;
            }
            if thread_ids.is_none() {
                thread_ids = Some(self.interrupt_ids_unless_busy().await);
            }
            let rejected = match thread_ids.as_ref().and_then(Option::as_ref) {
                None => !is_interrupt_id(iid),
                Some(ids) => !ids.contains(iid),
            };
            if rejected {
                return error_resp(id, "no_such_interrupt", format!("Unknown or already-consumed interrupt: {iid}"), None);
            }
        }
        let thread_aid = self.app.meta.thread_get(&self.thread_id).await.ok().flatten().and_then(|t| t.metadata.get("assistant_id").and_then(Value::as_str).map(String::from));
        let Some(assistant_id) = thread_aid.or_else(|| self.session.as_ref().map(|s| s.assistant_id.clone())) else {
            return error_resp(id, "no_such_run", "No interrupted run is bound to this thread.", None);
        };
        let resume: Map<String, Value> = entries.iter().map(|(i, _, r)| (i.clone(), r.clone())).collect();
        let mut p = Map::new();
        p.insert("assistant_id".into(), json!(assistant_id));
        p.insert("input".into(), Value::Object(resume));
        p.insert("force_resume".into(), json!(true));
        for k in ["update", "goto", "config", "metadata"] {
            p.insert(k.into(), params.get(k).cloned().unwrap_or(Value::Null));
        }
        if let Err((code, m)) = self.create_or_resume(&assistant_id, p).await {
            return error_resp(id, code, m, None);
        }
        if let Some(s) = &mut self.session {
            for (iid, _, _) in &entries {
                s.pending_interrupts.shift_remove(iid);
            }
        }
        let id = if id.is_null() { json!(0) } else { id };
        let meta = self.meta();
        success_resp(id, json!({}), Some(&meta))
    }

    /// `_create_or_resume_run`: a run of the thread streaming what the session needs; input on a
    /// thread waiting on interrupts resumes them.
    async fn create_or_resume(&mut self, assistant_id: &str, params: Map<String, Value>) -> Result<Run, (&'static str, String)> {
        let config = params.get("config").and_then(Value::as_object).cloned().unwrap_or_default();
        let checkpoint_id = checkpoint_id_of(&params).map_err(|m| ("invalid_argument", m))?;
        let input = params.get("input").filter(|v| !v.is_null()).cloned();
        let force_resume = params.get("force_resume").is_some_and(|v| !v.is_null() && v != &json!(false));
        let infer_resume = !force_resume && checkpoint_id.is_none();
        let current_status = match (&self.current_run_id, infer_resume) {
            (Some(r), true) => self.app.meta.run_get(r).await.ok().flatten().map(|r| r.status),
            _ => None,
        };
        let has_interrupts = input.is_some() && infer_resume && self.has_pending_interrupts().await;
        if has_interrupts
            && !keyed_by_interrupt_id(input.as_ref().unwrap_or(&Value::Null))
            && let Some(paused) = self.interrupt_ids_unless_busy().await
            && paused.len() > 1
        {
            return Err((
                "invalid_argument",
                format!("run.start input can't say which of the {} pending interrupts it answers; answer them with input.respond.", paused.len()),
            ));
        }
        let is_resume = input.is_some() && (force_resume || current_status == Some(RunStatus::Interrupted) || has_interrupts);
        let mut configurable = config.get("configurable").and_then(Value::as_object).cloned().unwrap_or_default();
        configurable.insert(V2_CONFIG_KEY.into(), json!(true));
        configurable.insert("thread_id".into(), json!(self.thread_id));
        let mut run_config = config.clone();
        run_config.insert("configurable".into(), Value::Object(configurable));
        let mut body = Map::new();
        body.insert("assistant_id".into(), json!(assistant_id));
        if is_resume {
            let mut c = Map::new();
            c.insert("resume".into(), input.clone().unwrap_or(Value::Null));
            for k in ["update", "goto"] {
                if let Some(v) = params.get(k).filter(|v| !v.is_null()) {
                    c.insert(k.into(), v.clone());
                }
            }
            body.insert("command".into(), Value::Object(c));
        } else if let Some(i) = &input {
            body.insert("input".into(), i.clone());
        }
        body.insert("config".into(), Value::Object(run_config));
        if let Some(m) = params.get("metadata").filter(|m| m.is_object()) {
            body.insert("metadata".into(), m.clone());
        }
        if let Some(c) = &checkpoint_id {
            body.insert("checkpoint_id".into(), json!(c));
        }
        body.insert("stream_mode".into(), json!(DEFAULT_RUN_STREAM_MODES));
        body.insert("stream_subgraphs".into(), json!(true));
        body.insert("stream_resumable".into(), json!(true));
        body.insert("on_completion".into(), json!("keep"));
        body.insert("after_seconds".into(), json!(0));
        body.insert("if_not_exists".into(), json!("create"));
        let strategy = params.get("multitaskStrategy").and_then(Value::as_str).filter(|s| MULTITASK_STRATEGIES.contains(s)).unwrap_or("enqueue");
        body.insert("multitask_strategy".into(), json!(strategy));
        let req = RunRequest::from(body, self.who.clone(), self.headers.clone());
        create_run(&self.app, Some(&self.thread_id), req).await.map(|c| c.run).map_err(|e| ("unknown_error", e.detail))
    }

    /// `_has_pending_interrupts`.
    async fn has_pending_interrupts(&self) -> bool {
        if self.session.as_ref().is_some_and(|s| !s.pending_interrupts.is_empty()) {
            return true;
        }
        self.settled_interrupt_ids().await.is_some_and(|ids| !ids.is_empty())
    }

    /// The thread row's interrupt ids (`None`: no row).
    async fn persisted_interrupt_ids(&self) -> Option<(HashSet<String>, ThreadStatus)> {
        let t = self.app.meta.thread_get(&self.thread_id).await.ok()??;
        let ids = t.interrupts.as_ref().map(|i| interrupt_ids(i).collect()).unwrap_or_default();
        Some((ids, t.status))
    }

    /// `_collect_settled_interrupt_ids`: polling while the thread is still busy.
    async fn settled_interrupt_ids(&self) -> Option<HashSet<String>> {
        let (ids, _) = self.persisted_interrupt_ids().await?;
        if !ids.is_empty() {
            return Some(ids);
        }
        let deadline = tokio::time::Instant::now() + INTERRUPT_SETTLE;
        loop {
            let (ids, status) = self.persisted_interrupt_ids().await?;
            if status != ThreadStatus::Busy || !ids.is_empty() {
                return Some(ids);
            }
            if tokio::time::Instant::now() >= deadline {
                return Some(HashSet::new());
            }
            tokio::time::sleep(INTERRUPT_SETTLE_POLL).await;
        }
    }

    /// `_collect_interrupt_ids_unless_busy`.
    async fn interrupt_ids_unless_busy(&self) -> Option<HashSet<String>> {
        let (ids, status) = self.persisted_interrupt_ids().await?;
        (status != ThreadStatus::Busy).then_some(ids)
    }
}

/// Interrupt ids in a thread row's `{task_id: [interrupt, …]}`.
fn interrupt_ids(v: &Value) -> impl Iterator<Item = String> + '_ {
    v.as_object().into_iter().flat_map(|m| m.values()).filter_map(Value::as_array).flatten().filter_map(|e| e.get("id").and_then(Value::as_str).map(String::from))
}

/// `_keyed_by_interrupt_id`.
fn keyed_by_interrupt_id(v: &Value) -> bool {
    v.as_object().is_some_and(|m| !m.is_empty() && m.keys().all(|k| is_interrupt_id(k)))
}

/// Python's `repr()` of a string.
fn py_repr(s: &str) -> String {
    if s.contains('\'') && !s.contains('"') { format!("\"{s}\"") } else { format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'")) }
}

/// `_checkpoint_id_from_run_start_config`.
fn checkpoint_id_of(params: &Map<String, Value>) -> Result<Option<String>, String> {
    match params.get("config").and_then(Value::as_object).and_then(|c| c.get("configurable")).and_then(Value::as_object).and_then(|c| c.get("checkpoint_id")) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if !s.trim().is_empty() => Ok(Some(s.clone())),
        Some(_) => Err("config.configurable.checkpoint_id must be a non-empty string.".into()),
    }
}

/// `_langsmith_tracer_from_run_start` (validated only: no LangSmith tracing here).
fn validate_langsmith_tracer(params: &Map<String, Value>) -> Result<(), String> {
    let t = match params.get("langsmith_tracer") {
        None | Some(Value::Null) => return Ok(()),
        Some(Value::Object(m)) => m,
        Some(_) => return Err("langsmith_tracer must be an object.".into()),
    };
    let mut unknown: Vec<&String> = t.keys().filter(|k| !matches!(k.as_str(), "project_name" | "example_id")).collect();
    if !unknown.is_empty() {
        unknown.sort();
        let list: Vec<String> = unknown.iter().map(|k| py_repr(k)).collect();
        return Err(format!("langsmith_tracer has unsupported fields: [{}].", list.join(", ")));
    }
    for (k, v) in t {
        if !v.is_string() {
            return Err(format!("langsmith_tracer.{k} must be a string."));
        }
    }
    Ok(())
}

/// `_normalize_respond_entries`: `(interrupt_id, namespace, response)` from one response or a
/// `responses` batch.
fn respond_entries(params: &Map<String, Value>) -> Result<Vec<(String, Ns, Value)>, String> {
    let ns_of = |v: Option<&Value>| -> Result<Ns, String> {
        match v {
            None => Ok(Vec::new()),
            Some(v) => str_list(v).ok_or_else(|| "input.respond requires namespace to be a list of strings.".to_string()),
        }
    };
    if let Some(Value::Array(rs)) = params.get("responses") {
        if rs.is_empty() {
            return Err("input.respond requires at least one response.".into());
        }
        let mut out = Vec::new();
        for e in rs {
            let Some(m) = e.as_object() else { return Err("input.respond responses entries must be objects.".into()) };
            let Some(iid) = sget(m, "interrupt_id") else { return Err("input.respond responses entries require an interrupt_id.".into()) };
            out.push((iid.to_string(), ns_of(m.get("namespace"))?, m.get("response").cloned().unwrap_or(Value::Null)));
        }
        return Ok(out);
    }
    let Some(iid) = sget(params, "interrupt_id") else { return Err("input.respond requires an interrupt_id.".into()) };
    Ok(vec![(iid.to_string(), ns_of(params.get("namespace"))?, params.get("response").cloned().unwrap_or(Value::Null))])
}

// ------------------------------------------------------------------------------ routes

fn json_response(status: StatusCode, v: Value) -> Response {
    crate::api::json_with(status, v, &[])
}

fn detail(status: StatusCode, msg: impl Into<String>) -> Response {
    json_response(status, json!({"detail": msg.into()}))
}

fn valid_uuid(id: &str) -> bool {
    uuid::Uuid::parse_str(id).is_ok()
}

fn sse_event_frame(ev: &Value) -> Bytes {
    let method = ev.get("method").and_then(Value::as_str).unwrap_or("event").replace(['\r', '\n'], "");
    let data = crate::jsonfmt::dumps(ev);
    match ev.get("seq").and_then(Value::as_u64) {
        Some(s) => Bytes::from(format!("event: {method}\r\ndata: {data}\r\nid: {s}\r\n\r\n")),
        None => Bytes::from(format!("event: {method}\r\ndata: {data}\r\n\r\n")),
    }
}

/// `POST /threads/{thread_id}/stream/events`: SSE of the thread's protocol events matching the
/// body's filter, replayed from the thread's first retained event (`since` drops what the
/// client has); a thread the caller may not read is 404 before the stream starts.
async fn thread_events(State(app): State<App>, who: ReqAuth, Path(thread_id): Path<String>, headers: HeaderMap, body: Bytes) -> Response {
    if !valid_uuid(&thread_id) {
        return detail(StatusCode::UNPROCESSABLE_ENTITY, "Invalid thread ID: must be a UUID");
    }
    let Ok(body) = serde_json::from_slice::<Value>(&body) else {
        return detail(StatusCode::BAD_REQUEST, "Invalid JSON body");
    };
    let channels = match body.get("channels") {
        Some(Value::Array(a)) if !a.is_empty() => a,
        _ => return detail(StatusCode::BAD_REQUEST, "channels is required and must be a non-empty array"),
    };
    let mut bad = Vec::new();
    let mut valid = HashSet::new();
    for c in channels {
        match c.as_str() {
            Some(s) if is_supported_channel(s) => {
                valid.insert(s.to_string());
            }
            Some(s) => bad.push(s.to_string()),
            None => bad.push(c.to_string()),
        }
    }
    if !bad.is_empty() {
        bad.truncate(5);
        return detail(
            StatusCode::BAD_REQUEST,
            format!(
                "channels contains unsupported entries: {}. Allowed: values, updates, messages, tools, custom, lifecycle, input, tasks, or any `custom:<name>`.",
                bad.join(", ")
            ),
        );
    }
    let namespaces = body.get("namespaces").and_then(Value::as_array).map(|a| a.iter().filter_map(str_list).collect::<Vec<Ns>>()).filter(|v| !v.is_empty());
    let depth = as_nonneg_int(body.get("depth")).map(|d| d as usize);
    let since = as_nonneg_int(body.get("since"));
    // checked before the 200: clients retry a 200 that ends in an error
    if let Err(e) = crate::api::threads::authorized_thread(&app, &who, &thread_id, "read", json!({})).await {
        return e.into_response();
    }
    let hdrs = app.http_cfg.configurable_headers(&headers);
    let mut mgr = Manager::new(app.clone(), who, hdrs, thread_id.clone(), false);
    mgr.install_subscription(Sub { id: uuid::Uuid::new_v4().to_string(), channels: valid, namespaces, depth, active: true });
    let (src_tx, mut src_rx) = mpsc::unbounded_channel();
    let feeder = tokio::spawn(feed_thread(app, thread_id, src_tx));
    let (out_tx, out_rx) = mpsc::channel::<Bytes>(256);
    tokio::spawn(async move {
        let mut recent: VecDeque<String> = VecDeque::new();
        let mut delivered: HashSet<String> = HashSet::new();
        let mut beat = tokio::time::interval(HEARTBEAT);
        beat.tick().await;
        'outer: loop {
            tokio::select! {
                biased;
                _ = out_tx.closed() => break,
                src = src_rx.recv() => {
                    let Some(src) = src else { break };
                    if matches!(src, Source::Ended) {
                        let frame = format!("event: error\r\ndata: {}\r\n\r\n", thread_stream_failed());
                        let _ = out_tx.send(Bytes::from(frame)).await;
                        break;
                    }
                    mgr.on_source(src).await;
                    for ev in mgr.take_out() {
                        let Some(eid) = ev.get("event_id").and_then(Value::as_str).map(String::from) else { continue };
                        if delivered.contains(&eid) {
                            continue;
                        }
                        if since.is_some_and(|s| ev.get("seq").and_then(Value::as_u64).unwrap_or(0) <= s) {
                            continue;
                        }
                        if recent.len() == DEDUP_WINDOW && let Some(old) = recent.pop_front() {
                            delivered.remove(&old);
                        }
                        recent.push_back(eid.clone());
                        delivered.insert(eid);
                        if out_tx.send(sse_event_frame(&ev)).await.is_err() {
                            break 'outer;
                        }
                    }
                }
                _ = beat.tick() => {
                    if out_tx.send(Bytes::from_static(b": heartbeat\r\n\r\n")).await.is_err() {
                        break;
                    }
                }
            }
        }
        feeder.abort();
    });
    let stream = futures::stream::unfold(out_rx, |mut rx| async move { rx.recv().await.map(|b| (Ok::<_, Infallible>(b), rx)) });
    let mut r = Response::new(axum::body::Body::from_stream(stream));
    crate::api::runs::sse_headers(&mut r);
    r
}

/// `POST /threads/{thread_id}/commands`: one command against a fresh manager.
async fn thread_command(State(app): State<App>, who: ReqAuth, Path(thread_id): Path<String>, headers: HeaderMap, body: Bytes) -> Response {
    let Ok(payload) = serde_json::from_slice::<Value>(&body) else {
        return detail(StatusCode::BAD_REQUEST, "Invalid JSON body");
    };
    if !payload.is_object() || !payload.get("id").is_some_and(Value::is_i64) || !payload.get("method").is_some_and(Value::is_string) {
        tracing::warn!(thread_id = %thread_id, "Rejected malformed event streaming command");
        let id = payload.get("id").cloned().unwrap_or(Value::Null);
        return json_response(
            StatusCode::BAD_REQUEST,
            error_resp(if payload.is_object() { id } else { Value::Null }, "invalid_argument", "Protocol commands must include an integer id and string method.", None),
        );
    }
    let hdrs = app.http_cfg.configurable_headers(&headers);
    let mut mgr = Manager::new(app, who, hdrs, thread_id, true);
    let resp = mgr.handle_command(&payload).await;
    json_response(StatusCode::OK, resp)
}

/// `WS /threads/{thread_id}/stream/events`.
async fn thread_websocket(State(app): State<App>, who: ReqAuth, Path(thread_id): Path<String>, headers: HeaderMap, ws: WebSocketUpgrade) -> Response {
    let hdrs = app.http_cfg.configurable_headers(&headers);
    let ctx = crate::encryption::current_context();
    ws.on_upgrade(move |socket| crate::encryption::with_context(ctx, ws_session(socket, app, who, hdrs, thread_id)))
}

async fn ws_send(socket: &mut WebSocket, v: &Value) -> bool {
    socket.send(Message::Text(v.to_string().into())).await.is_ok()
}

async fn ws_close(socket: &mut WebSocket, code: u16, reason: &str) {
    let _ = socket.send(Message::Close(Some(CloseFrame { code, reason: reason.to_string().into() }))).await;
}

/// `_close_for_failed_access_check`.
async fn close_for_access(socket: &mut WebSocket, status: StatusCode) {
    if status.as_u16() < 500 {
        ws_close(socket, 4000 + status.as_u16(), "").await;
    } else {
        ws_send(socket, &thread_stream_failed()).await;
        ws_close(socket, 1011, "thread stream ended").await;
    }
}

/// The socket's loop: commands in (responses after the events they produced), the thread's
/// events out. A thread not created yet (404) waits for a `run.start`; another command first
/// closes with 4404.
async fn ws_session(mut socket: WebSocket, app: App, who: ReqAuth, headers: Map<String, Value>, thread_id: String) {
    if !valid_uuid(&thread_id) {
        close_for_access(&mut socket, StatusCode::UNPROCESSABLE_ENTITY).await;
        return;
    }
    let mut awaiting = false;
    match crate::api::threads::authorized_thread(&app, &who, &thread_id, "read", json!({})).await {
        Ok(_) => {}
        Err(e) if e.status == StatusCode::NOT_FOUND => awaiting = true,
        Err(e) => {
            close_for_access(&mut socket, e.status).await;
            return;
        }
    }
    let (src_tx, mut src_rx) = mpsc::unbounded_channel();
    let mut feeder = (!awaiting).then(|| tokio::spawn(feed_thread(app.clone(), thread_id.clone(), src_tx.clone())));
    let mut mgr = Manager::new(app.clone(), who.clone(), headers, thread_id.clone(), true);
    loop {
        tokio::select! {
            msg = socket.recv() => {
                let text = match msg {
                    Some(Ok(Message::Text(t))) => t.as_str().to_string(),
                    Some(Ok(Message::Binary(b))) => String::from_utf8_lossy(&b).into_owned(),
                    Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
                    _ => break,
                };
                let Ok(payload) = serde_json::from_str::<Value>(&text) else {
                    if !ws_send(&mut socket, &error_resp(Value::Null, "invalid_argument", "Protocol commands must be valid JSON.", None)).await {
                        break;
                    }
                    continue;
                };
                if !payload.is_object() || !payload.get("id").is_some_and(Value::is_i64) || !payload.get("method").is_some_and(Value::is_string) {
                    let id = if payload.is_object() { payload.get("id").cloned().unwrap_or(Value::Null) } else { Value::Null };
                    if !ws_send(&mut socket, &error_resp(id, "invalid_argument", "Protocol commands must include an integer id and string method.", None)).await {
                        break;
                    }
                    continue;
                }
                if awaiting && payload["method"] != "run.start" {
                    ws_close(&mut socket, 4404, "").await;
                    break;
                }
                let resp = mgr.handle_command(&payload).await;
                // events a command produced (subscription replays) go out before its response
                let mut ok = true;
                for ev in mgr.take_out() {
                    if !ws_send(&mut socket, &ev).await {
                        ok = false;
                        break;
                    }
                }
                if !ok || !ws_send(&mut socket, &resp).await {
                    break;
                }
                if awaiting && resp.get("type").and_then(Value::as_str) == Some("success") {
                    if let Err(e) = crate::api::threads::authorized_thread(&app, &who, &thread_id, "read", json!({})).await {
                        close_for_access(&mut socket, e.status).await;
                        break;
                    }
                    feeder = Some(tokio::spawn(feed_thread(app.clone(), thread_id.clone(), src_tx.clone())));
                    awaiting = false;
                }
            }
            src = src_rx.recv() => {
                let Some(src) = src else { break };
                if matches!(src, Source::Ended) {
                    ws_send(&mut socket, &thread_stream_failed()).await;
                    ws_close(&mut socket, 1011, "thread stream ended").await;
                    break;
                }
                mgr.on_source(src).await;
                let mut ok = true;
                for ev in mgr.take_out() {
                    if !ws_send(&mut socket, &ev).await {
                        ok = false;
                        break;
                    }
                }
                if !ok {
                    break;
                }
            }
        }
    }
    if let Some(f) = feeder {
        f.abort();
    }
}
