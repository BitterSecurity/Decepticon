//! A `tools/call` whose run stops at an interrupt (`langgraph_api.api.mcp._pauses`,
//! `_call_thread`, `_request_state`, `_outcome`).
//!
//! - Older protocols (and a client on the newer one that never answers): the run is thread-less
//!   and a pause is an error result with the pause notice and the interrupts.
//! - Protocol `2026-07-28` with the `elicitation` capability: the call runs on a thread of its own
//!   (created with a TTL of a day, bounded by the operator's thread TTL); an interrupt answers
//!   `input_required` with the round's `elicitation/create` requests and a `requestState`
//!   (`<thread id>.<token>`). The client calls again with the state and its `inputResponses`; the
//!   answers resume the run (a run whose id derives from the state, so a repeated call joins it)
//!   until it completes, fails, or the client declines / cancels. The thread's metadata binds the
//!   call (`mcp_call`: a digest of the assistant, tool and arguments, a verifier of the state, the
//!   digest of what was asked, how it ended); a finished call's thread is deleted (first call) or
//!   expires within 10 minutes.
//! - Without the capability, a call that would ask is a `-32021` error naming the modes it needs.

use std::collections::HashMap;

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use bytes::Bytes;
use futures::future::BoxFuture;
use hmac::{Hmac, KeyInit, Mac};
use serde_json::{Map, Value, json};
use sha2::Sha256;

use crate::auth::ReqAuth;
use crate::error::{ApiError, ApiResult};
use crate::mcp_elicitation::{ElicitError, Reply, Round, UNASKABLE_INPUT_MESSAGE, digest, hex};
use crate::runs::{RunRequest, create_run};
use crate::state::App;

pub const PAUSED_TOOL_MESSAGE: &str = "This tool paused to ask for human input, and this client can't answer it.";
pub const UNRESUMABLE_PAUSE_MESSAGE: &str = "This tool paused to ask for human input, and this call can't be resumed.";
const RUN_FAILED_MESSAGE: &str = "The tool's run failed.";
const INVALID_REQUEST_STATE: &str = "Invalid or expired requestState";
const BREAKPOINT_MESSAGE: &str = "This tool stopped at a breakpoint (interrupt_before or interrupt_after), which can't be resumed over MCP.";
const PAUSED_CALL_TTL_MINUTES: f64 = 24.0 * 60.0;
const FINISHED_CALL_TTL_MINUTES: f64 = 10.0;
const BINDING_KEY: &str = "mcp_call";
pub const INVALID_PARAMS: i64 = -32602;
pub const INTERNAL_ERROR: i64 = -32603;
pub const MISSING_REQUIRED_CLIENT_CAPABILITY: i64 = -32021;

/// A JSON-RPC error (`MCPError`).
#[derive(Debug, Clone, PartialEq)]
pub struct McpError {
    pub code: i64,
    pub message: String,
    pub data: Option<Value>,
}

impl McpError {
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        McpError { code, message: message.into(), data: None }
    }

    pub fn invalid_params(message: impl Into<String>) -> Self {
        Self::new(INVALID_PARAMS, message)
    }

    pub fn internal() -> Self {
        Self::new(INTERNAL_ERROR, "Internal server error")
    }

    fn invalid_state() -> Self {
        Self::invalid_params(INVALID_REQUEST_STATE)
    }

    /// `ElicitationRequired`.
    fn elicitation_required(modes: &[&str]) -> Self {
        let mut elicitation = Map::new();
        for m in modes {
            elicitation.insert((*m).into(), json!({}));
        }
        McpError {
            code: MISSING_REQUIRED_CLIENT_CAPABILITY,
            message: format!("This tool asks for human input and needs {} elicitation.", modes.join(" and ")),
            data: Some(json!({"requiredCapabilities": {"elicitation": elicitation}})),
        }
    }

    /// `_failures_as_mcp_errors`: an API client error is `-32602` with its detail.
    pub fn from_api(e: &ApiError) -> Self {
        if e.status.is_client_error() {
            let detail = if e.detail.is_empty() { e.status.canonical_reason().unwrap_or_default().to_string() } else { e.detail.clone() };
            return Self::invalid_params(detail);
        }
        Self::internal()
    }
}

/// What can stop a call.
#[derive(Debug)]
enum Fail {
    Mcp(McpError),
    /// `ElicitationRequired`
    Required(McpError),
    Unaskable(String),
    Api(ApiError),
}

impl From<ElicitError> for Fail {
    fn from(e: ElicitError) -> Self {
        match e {
            ElicitError::Unaskable(m) => Fail::Unaskable(m),
            ElicitError::InvalidAnswer(m) => Fail::Mcp(McpError::invalid_params(m)),
        }
    }
}

impl From<ApiError> for Fail {
    fn from(e: ApiError) -> Self {
        Fail::Api(e)
    }
}

impl Fail {
    fn into_mcp(self) -> McpError {
        match self {
            Fail::Mcp(e) | Fail::Required(e) => e,
            Fail::Api(e) => McpError::from_api(&e),
            Fail::Unaskable(_) => McpError::internal(),
        }
    }
}

type R<T> = Result<T, Fail>;

fn text(t: impl Into<String>) -> Value {
    json!({"type": "text", "text": t.into()})
}

/// A `tools/call` result.
#[derive(Debug, Clone, PartialEq)]
pub enum ToolResult {
    /// `CallToolResult`
    Complete(Value),
    /// `InputRequiredResult`
    InputRequired { input_requests: Value, request_state: String },
}

impl ToolResult {
    /// The result as sent on a protocol (`resultType` on the newer one).
    pub fn render(&self, modern: bool) -> Value {
        match self {
            ToolResult::Complete(v) => {
                let mut v = v.clone();
                if modern && let Value::Object(m) = &mut v {
                    m.insert("resultType".into(), json!("complete"));
                }
                v
            }
            ToolResult::InputRequired { input_requests, request_state } => {
                json!({"inputRequests": input_requests, "requestState": request_state, "resultType": "input_required"})
            }
        }
    }
}

/// `RunOutcome`.
#[derive(Debug, Clone)]
enum Outcome {
    Completed(Value),
    Failed(String),
    Paused(Vec<Value>),
}

impl Outcome {
    fn tool_result(&self) -> ToolResult {
        match self {
            Outcome::Completed(v) => ToolResult::Complete(json!({"content": [text(crate::jsonfmt::dumps(v))], "isError": false})),
            Outcome::Failed(m) => ToolResult::Complete(json!({"content": [text(m.clone())], "isError": true})),
            Outcome::Paused(_) => ToolResult::Complete(json!({"content": [], "isError": true})),
        }
    }

    fn notice(interrupts: &[Value], message: &str) -> ToolResult {
        ToolResult::Complete(json!({"content": [text(message), text(crate::jsonfmt::dumps(interrupts))], "isError": true}))
    }
}

/// `patch_interrupt`: `{"id", "value"}` and the `response_schema` if any.
fn patch_interrupt(i: &Value) -> Value {
    let mut m = Map::new();
    m.insert("id".into(), i.get("id").cloned().unwrap_or(Value::Null));
    m.insert("value".into(), i.get("value").cloned().unwrap_or(Value::Null));
    if let Some(s) = i.get("response_schema").filter(|s| !s.is_null()) {
        m.insert("response_schema".into(), s.clone());
    }
    Value::Object(m)
}

/// `parse_outcome`: a run's output.
fn parse_outcome(out: Value) -> Outcome {
    if let Some(err) = out.as_object().filter(|m| m.len() == 1).and_then(|m| m.get("__error__")) {
        let msg = match (err.get("error").and_then(Value::as_str), err.get("message").and_then(Value::as_str)) {
            (Some(n), Some(m)) if !m.is_empty() => format!("{n}: {m}"),
            (Some(n), _) => n.to_string(),
            _ => RUN_FAILED_MESSAGE.into(),
        };
        return Outcome::Failed(msg);
    }
    if let Some(ints) = out.get("__interrupt__").and_then(Value::as_array).filter(|a| !a.is_empty()) {
        return Outcome::Paused(ints.iter().map(patch_interrupt).collect());
    }
    Outcome::Completed(out)
}

/// The modes a client can elicit with (`ElicitationModes`).
#[derive(Debug, Clone, Default)]
pub struct Modes(Vec<&'static str>);

impl Modes {
    /// From the client capabilities of the request envelope.
    pub fn of(capabilities: Option<&Value>) -> Modes {
        let Some(e) = capabilities.and_then(|c| c.get("elicitation")).filter(|e| e.is_object()) else { return Modes(Vec::new()) };
        let mut declared = Vec::new();
        if e.get("form").is_some_and(|f| !f.is_null()) {
            declared.push("form");
        }
        if e.get("url").is_some_and(|f| !f.is_null()) {
            declared.push("url");
        }
        if declared.is_empty() {
            declared.push("form");
        }
        Modes(declared)
    }

    fn require(&self, needed: &[&'static str]) -> R<()> {
        if needed.iter().all(|m| self.0.contains(m)) { Ok(()) } else { Err(Fail::Required(McpError::elicitation_required(needed))) }
    }
}

/// How a pause is handled (`pause_policy`).
pub enum Policy {
    /// `ReportPause`: older protocols.
    Report(&'static str),
    /// `RequireElicitation`: the newer protocol without the capability.
    Require,
    /// `ElicitAnswers`
    Elicit(Modes),
}

impl Policy {
    pub fn of(modern: bool, capabilities: Option<&Value>) -> Policy {
        if !modern {
            return Policy::Report(PAUSED_TOOL_MESSAGE);
        }
        let modes = Modes::of(capabilities);
        if modes.0.is_empty() { Policy::Require } else { Policy::Elicit(modes) }
    }
}

/// `ToolCallParams` (validated).
#[derive(Debug, Clone)]
pub struct CallParams {
    pub name: String,
    pub arguments: Option<Map<String, Value>>,
    pub context: Option<Map<String, Value>>,
    pub request_state: Option<String>,
    pub answers: Map<String, Value>,
}

impl CallParams {
    fn input(&self) -> Value {
        Value::Object(self.arguments.clone().unwrap_or_default())
    }

    fn digest(&self, assistant_id: &str) -> String {
        digest(&[&json!(assistant_id), &json!(self.name), &self.input()])
    }
}

/// The caller and the assistant a call runs.
pub struct Tool<'a> {
    pub app: &'a App,
    pub who: &'a ReqAuth,
    pub headers: &'a HeaderMap,
    pub assistant_id: String,
}

impl Tool<'_> {
    fn run_body(&self, params: &CallParams) -> Map<String, Value> {
        let mut body = Map::new();
        body.insert("assistant_id".into(), json!(self.assistant_id));
        body.insert("input".into(), params.input());
        if let Some(c) = &params.context {
            body.insert("context".into(), Value::Object(c.clone()));
        }
        body
    }

    fn request(&self, body: Map<String, Value>) -> RunRequest {
        RunRequest::from(body, self.who.clone(), self.app.http_cfg.configurable_headers(self.headers))
    }

    /// `run_once`: a thread-less run.
    async fn run_once(&self, params: &CallParams) -> R<Outcome> {
        let created = create_run(self.app, None, self.request(self.run_body(params))).await?;
        Ok(parse_outcome(crate::api::runs::run_output(self.app, &created.handle).await?))
    }

    fn thread(&self, thread_id: String) -> CallThread<'_> {
        CallThread { tool: self, thread_id }
    }

    /// `pauses.call`
    pub async fn call(&self, policy: &Policy, params: &CallParams) -> Result<ToolResult, McpError> {
        let r = match policy {
            Policy::Report(notice) => self.report(notice, params).await,
            Policy::Require => self.require(params).await,
            Policy::Elicit(modes) => self.elicit(modes, params).await,
        };
        r.map_err(|e| {
            if let Fail::Api(a) = &e
                && !a.status.is_client_error()
            {
                tracing::error!(detail = %a.detail, "MCP tool request failed");
            }
            e.into_mcp()
        })
    }

    async fn report(&self, notice: &str, params: &CallParams) -> R<ToolResult> {
        if params.request_state.is_some() {
            return Err(Fail::Mcp(McpError::invalid_state()));
        }
        Ok(match self.run_once(params).await? {
            Outcome::Paused(ints) => Outcome::notice(&ints, notice),
            o => o.tool_result(),
        })
    }

    async fn require(&self, params: &CallParams) -> R<ToolResult> {
        if params.request_state.is_some() {
            return self.elicit(&Modes::default(), params).await;
        }
        match self.run_once(params).await? {
            Outcome::Paused(ints) => match Round::of(&ints) {
                Err(ElicitError::Unaskable(m)) => Ok(unaskable(&m).tool_result()),
                Err(e) => Err(e.into()),
                Ok(round) => Err(Fail::Required(McpError::elicitation_required(&round.modes()))),
            },
            o => Ok(o.tool_result()),
        }
    }

    async fn elicit(&self, modes: &Modes, params: &CallParams) -> R<ToolResult> {
        match &params.request_state {
            None => {
                let thread = match self.new_thread().await {
                    Ok(t) => t,
                    Err(Fail::Api(e)) if e.status == StatusCode::FORBIDDEN => return self.report(UNRESUMABLE_PAUSE_MESSAGE, params).await,
                    Err(e) => return Err(e),
                };
                let state = RequestState::new(&thread.thread_id);
                let call = Eliciting { thread, params, state, modes, answers: params.answers.clone(), release: Release::Delete, verified: None };
                call.first().await
            }
            Some(raw) => {
                let state = RequestState::parse(raw).ok_or(Fail::Mcp(McpError::invalid_state()))?;
                let thread = self.thread(state.thread_id.hyphenated().to_string());
                let call = Eliciting { thread, params, state, modes, answers: params.answers.clone(), release: Release::ExpireSoon, verified: None };
                call.retry().await
            }
        }
    }

    async fn new_thread(&self) -> R<CallThread<'_>> {
        let body = json!({"ttl": {"ttl": self.ttl(PAUSED_CALL_TTL_MINUTES), "strategy": "delete"}});
        let t = call_api(crate::api::threads::create(State(self.app.clone()), self.who.clone(), Bytes::from(body.to_string())).await).await?;
        Ok(self.thread(t.get("thread_id").and_then(Value::as_str).unwrap_or_default().to_string()))
    }

    /// `_within_operator_ttl`
    fn ttl(&self, minutes: f64) -> Value {
        let m = match &self.app.settings.default_thread_ttl {
            Some(t) => minutes.min(t.ttl_minutes),
            None => minutes,
        };
        if m.fract() == 0.0 && m.abs() < 1e15 { json!(m as i64) } else { json!(m) }
    }
}

fn unaskable(m: &str) -> Outcome {
    Outcome::Failed(format!("{UNASKABLE_INPUT_MESSAGE}: {m}"))
}

/// An API handler's JSON answer.
async fn call_api(r: ApiResult<Response>) -> R<Value> {
    let resp = r?;
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX).await.map_err(|e| ApiError::internal(e.to_string()))?;
    if status.is_client_error() || status.is_server_error() {
        let detail = serde_json::from_slice::<Value>(&bytes).ok().and_then(|v| v.get("detail").and_then(Value::as_str).map(String::from)).unwrap_or_default();
        return Err(Fail::Api(ApiError::new(status, detail)));
    }
    Ok(serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

/// `_invalid_state_if_missing`
fn missing_is_invalid<T>(r: R<T>) -> R<T> {
    match r {
        Err(Fail::Api(e)) if e.status == StatusCode::NOT_FOUND => Err(Fail::Mcp(McpError::invalid_state())),
        other => other,
    }
}

/// `RequestState`: `<thread id>.<token>`.
#[derive(Debug, Clone)]
struct RequestState {
    thread_id: uuid::Uuid,
    token: String,
}

fn hmac_hex(key: &str, label: &[u8]) -> String {
    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(key.as_bytes()).expect("hmac takes any key");
    mac.update(label);
    hex(&mac.finalize().into_bytes())
}

/// `uuid.UUID(text)`: hex digits with any `-`, optional braces and `urn:uuid:`.
fn py_uuid(s: &str) -> Option<uuid::Uuid> {
    let h = s.replace("urn:", "").replace("uuid:", "");
    let h = h.trim_matches(['{', '}']).replace('-', "");
    if h.len() != 32 || !h.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    uuid::Uuid::parse_str(&h).ok()
}

impl RequestState {
    fn new(thread_id: &str) -> Self {
        let mut buf = [0u8; 32];
        getrandom::fill(&mut buf).expect("system randomness");
        use base64::Engine as _;
        RequestState { thread_id: py_uuid(thread_id).unwrap_or_default(), token: base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(buf) }
    }

    fn parse(raw: &str) -> Option<Self> {
        let (tid, token) = raw.split_once('.').unwrap_or((raw, ""));
        let thread_id = py_uuid(tid)?;
        (!token.is_empty()).then(|| RequestState { thread_id, token: token.to_string() })
    }

    fn verifier(&self) -> String {
        hmac_hex(&self.token, b"stored")
    }

    fn run_id(&self) -> String {
        uuid::Uuid::new_v5(&self.thread_id, self.verifier().as_bytes()).to_string()
    }

    fn next(&self) -> Self {
        RequestState { thread_id: self.thread_id, token: hmac_hex(&self.token, b"next-round") }
    }
}

impl std::fmt::Display for RequestState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}", self.thread_id.hyphenated(), self.token)
    }
}

/// `Binding`: the call a thread serves, in its metadata.
#[derive(Debug, Clone, PartialEq)]
struct Binding {
    call: String,
    state: String,
    asked: String,
    ended: Option<String>,
}

impl Binding {
    fn of(call: &str, state: &RequestState, asked: &Round, ended: Option<&str>) -> Self {
        Binding { call: call.into(), state: state.verifier(), asked: asked.digest(), ended: ended.map(String::from) }
    }

    fn stored(metadata: Option<&Value>) -> Option<Self> {
        let b = metadata?.get(BINDING_KEY)?.as_object()?;
        let s = |k: &str| b.get(k).and_then(Value::as_str).map(String::from);
        let ended = match b.get("ended") {
            None | Some(Value::Null) => None,
            Some(Value::String(e)) if e == "decline" || e == "cancel" => Some(e.clone()),
            Some(_) => return None,
        };
        Some(Binding { call: s("call")?, state: s("state")?, asked: s("asked")?, ended })
    }

    fn verified(metadata: Option<&Value>, call: &str, state: &RequestState) -> R<Self> {
        match Self::stored(metadata) {
            Some(b) if b.admits(call, state) || b.admits(call, &state.next()) => Ok(b),
            _ => Err(Fail::Mcp(McpError::invalid_state())),
        }
    }

    fn admits(&self, call: &str, state: &RequestState) -> bool {
        self.call == call && self.state == state.verifier()
    }

    fn metadata(&self) -> Value {
        let mut m = Map::new();
        m.insert("call".into(), json!(self.call));
        m.insert("state".into(), json!(self.state));
        m.insert("asked".into(), json!(self.asked));
        if let Some(e) = &self.ended {
            m.insert("ended".into(), json!(e));
        }
        json!({ BINDING_KEY: m })
    }
}

/// `CallThread`: the thread of one call, through the API as the caller.
struct CallThread<'a> {
    tool: &'a Tool<'a>,
    thread_id: String,
}

impl CallThread<'_> {
    fn app(&self) -> App {
        self.tool.app.clone()
    }

    async fn get(&self) -> R<Value> {
        missing_is_invalid(call_api(crate::api::threads::get_one(State(self.app()), self.tool.who.clone(), Path(self.thread_id.clone())).await).await)
    }

    async fn pending(&self, thread: &Value) -> R<Vec<Value>> {
        if thread.get("status").and_then(Value::as_str) != Some("interrupted") {
            return Ok(Vec::new());
        }
        let state = missing_is_invalid(
            call_api(crate::api::threads::get_state(State(self.app()), self.tool.who.clone(), Path(self.thread_id.clone()), Query(HashMap::new())).await).await,
        )?;
        Ok(state
            .get("tasks")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .flat_map(|t| t.get("interrupts").and_then(Value::as_array).cloned().unwrap_or_default())
            .collect())
    }

    async fn update(&self, metadata: Value, ttl_minutes: f64) -> R<Value> {
        let body = json!({"metadata": metadata, "ttl": {"ttl": self.tool.ttl(ttl_minutes), "strategy": "delete"}});
        call_api(crate::api::threads::update(State(self.app()), self.tool.who.clone(), Path(self.thread_id.clone()), Bytes::from(body.to_string())).await).await
    }

    async fn bind(&self, binding: &Binding, replacing: Option<&Binding>) -> R<()> {
        if Some(binding) == replacing {
            return Ok(());
        }
        if let Some(rep) = replacing {
            let bound = Binding::stored(self.get().await?.get("metadata"));
            if bound.as_ref() != Some(rep) && bound.as_ref() != Some(binding) {
                return Ok(());
            }
        }
        self.update(binding.metadata(), PAUSED_CALL_TTL_MINUTES).await.map(|_| ())
    }

    /// `run`: a run of the call on the thread.
    async fn run(&self, params: &CallParams) -> R<Outcome> {
        let mut body = self.tool.run_body(params);
        body.insert("durability".into(), json!("exit"));
        let created = create_run(self.tool.app, Some(&self.thread_id), self.tool.request(body)).await?;
        let out = crate::api::runs::run_output(self.tool.app, &created.handle).await?;
        self.outcome(out).await
    }

    async fn resume(&self, value: Value, state: &RequestState, context: Option<&Map<String, Value>>) -> R<Outcome> {
        // the resuming run gets the id the request state derives (stored with the run, so a
        // repeated answer joins it — after a restart too — as the reference does)
        if self.resumed_run(state).await?.is_some() {
            return self.join(state).await;
        }
        let mut body = Map::new();
        body.insert("assistant_id".into(), json!(self.tool.assistant_id));
        body.insert("command".into(), json!({"resume": value}));
        body.insert("multitask_strategy".into(), json!("reject"));
        body.insert("durability".into(), json!("exit"));
        if let Some(c) = context {
            body.insert("context".into(), Value::Object(c.clone()));
        }
        let mut req = self.tool.request(body);
        req.run_id = Some(state.run_id());
        match create_run(self.tool.app, Some(&self.thread_id), req).await {
            Ok(c) => {
                let out = crate::api::runs::run_output(self.tool.app, &c.handle).await?;
                self.outcome(out).await
            }
            Err(e) if e.status == StatusCode::NOT_FOUND => Err(Fail::Mcp(McpError::invalid_state())),
            Err(e) if e.status == StatusCode::CONFLICT => self.join(state).await,
            Err(e) => Err(Fail::Api(e)),
        }
    }

    async fn join(&self, state: &RequestState) -> R<Outcome> {
        let Some(run_id) = self.resumed_run(state).await? else { return Err(Fail::Mcp(McpError::invalid_state())) };
        let out = missing_is_invalid(call_api(crate::api::runs::join(State(self.app()), self.tool.who.clone(), Path((self.thread_id.clone(), run_id))).await).await)?;
        self.outcome(out).await
    }

    /// `resumed_with`: the run resuming with this state, if it exists.
    async fn resumed_run(&self, state: &RequestState) -> R<Option<String>> {
        let run_id = state.run_id();
        match call_api(crate::api::runs::get_one(State(self.app()), self.tool.who.clone(), Path((self.thread_id.clone(), run_id.clone()))).await).await {
            Ok(_) => Ok(Some(run_id)),
            Err(Fail::Api(e)) if e.status == StatusCode::NOT_FOUND => Ok(None),
            Err(e) => Err(e),
        }
    }

    async fn delete(&self) {
        let r = call_api(crate::api::threads::delete(State(self.app()), self.tool.who.clone(), Path(self.thread_id.clone())).await).await;
        if let Err(Fail::Api(e)) = r
            && e.status != StatusCode::NOT_FOUND
        {
            tracing::warn!(thread_id = %self.thread_id, status_code = e.status.as_u16(), "Could not delete a finished MCP call's thread");
        }
    }

    async fn expire_soon(&self) {
        if let Err(Fail::Api(e)) = self.update(json!({}), FINISHED_CALL_TTL_MINUTES).await
            && e.status != StatusCode::NOT_FOUND
        {
            tracing::warn!(thread_id = %self.thread_id, status_code = e.status.as_u16(), "Could not shorten a finished MCP call's TTL");
        }
    }

    async fn outcome(&self, value: Value) -> R<Outcome> {
        let o = parse_outcome(value);
        if matches!(o, Outcome::Failed(_)) {
            return Ok(o);
        }
        let thread = self.get().await?;
        match thread.get("status").and_then(Value::as_str) {
            Some("busy") => Err(Fail::Mcp(McpError::invalid_state())),
            Some("interrupted") => {
                let ints = self.pending(&thread).await?;
                Ok(if ints.is_empty() { Outcome::Failed(BREAKPOINT_MESSAGE.into()) } else { Outcome::Paused(ints) })
            }
            _ => Ok(o),
        }
    }
}

#[derive(Clone, Copy)]
enum Release {
    Delete,
    ExpireSoon,
}

/// `ElicitingCall`.
#[derive(Clone)]
struct Eliciting<'a> {
    thread: CallThread<'a>,
    params: &'a CallParams,
    state: RequestState,
    modes: &'a Modes,
    answers: Map<String, Value>,
    release: Release,
    verified: Option<Binding>,
}

impl Clone for CallThread<'_> {
    fn clone(&self) -> Self {
        CallThread { tool: self.tool, thread_id: self.thread_id.clone() }
    }
}

impl<'a> Eliciting<'a> {
    async fn release(&self) {
        match self.release {
            Release::Delete => self.thread.delete().await,
            Release::ExpireSoon => self.thread.expire_soon().await,
        }
    }

    fn call_digest(&self) -> String {
        self.params.digest(&self.thread.tool.assistant_id)
    }

    fn next(&self) -> Self {
        let mut c = self.clone();
        c.state = self.state.next();
        c.answers = Map::new();
        c
    }

    async fn first(self) -> R<ToolResult> {
        let r = match self.thread.run(self.params).await {
            Ok(o) => self.settle(o).await,
            Err(e) => Err(e),
        };
        match r {
            Err(Fail::Unaskable(m)) => Ok(self.finish(unaskable(&m)).await),
            Err(e) => {
                self.release().await;
                Err(e)
            }
            ok => ok,
        }
    }

    async fn retry(self) -> R<ToolResult> {
        let snapshot = self.thread.get().await?;
        let digest = self.call_digest();
        let binding = Binding::verified(snapshot.get("metadata"), &digest, &self.state)?;
        if let Some(ended) = &binding.ended {
            return Ok(ended_outcome(ended).tool_result());
        }
        let mut call = self.clone();
        call.verified = Some(binding.clone());
        let r = if binding.admits(&digest, &self.state) { call.resume_from(&snapshot, &binding).await } else { call.next().resume_from(&snapshot, &binding).await };
        if let Err(Fail::Required(_)) = &r {
            self.release().await;
        }
        r
    }

    /// `_continue`
    async fn resume_from(&self, snapshot: &Value, binding: &Binding) -> R<ToolResult> {
        let r: R<ToolResult> = async {
            let interrupts = self.thread.pending(snapshot).await?;
            if !interrupts.is_empty() {
                let pending = Round::of(&interrupts)?;
                if pending.digest() == binding.asked {
                    return self.answer(pending).await;
                }
                if self.thread.resumed_run(&self.state).await?.is_none() {
                    let mut unanswered = self.clone();
                    unanswered.answers = Map::new();
                    return unanswered.answer(pending).await;
                }
            }
            let outcome = self.thread.join(&self.state).await?;
            self.next().settle(outcome).await
        }
        .await;
        match r {
            Err(Fail::Unaskable(m)) => Ok(self.finish(unaskable(&m)).await),
            other => other,
        }
    }

    fn settle(&self, outcome: Outcome) -> BoxFuture<'_, R<ToolResult>> {
        Box::pin(async move {
            match outcome {
                Outcome::Paused(ints) => self.answer(Round::of(&ints)?).await,
                o => Ok(self.finish(o).await),
            }
        })
    }

    fn answer(&self, pending: Round) -> BoxFuture<'_, R<ToolResult>> {
        Box::pin(async move {
            self.modes.require(&pending.modes())?;
            if !pending.answered_by(&self.answers) {
                return self.ask(&pending).await;
            }
            match pending.reply(&self.answers)? {
                Reply::End(refusal) => {
                    let ending = Binding::of(&self.call_digest(), &self.state, &pending, Some(refusal));
                    self.thread.bind(&ending, self.verified.as_ref()).await?;
                    Ok(self.finish(ended_outcome(refusal)).await)
                }
                Reply::Resume(value) => {
                    let outcome = self.thread.resume(value, &self.state, self.params.context.as_ref()).await?;
                    self.next().settle(outcome).await
                }
            }
        })
    }

    async fn ask(&self, pending: &Round) -> R<ToolResult> {
        let binding = Binding::of(&self.call_digest(), &self.state, pending, None);
        match self.thread.bind(&binding, self.verified.as_ref()).await {
            Err(Fail::Api(e)) if e.status == StatusCode::FORBIDDEN => return Ok(self.finish(Outcome::Failed(UNRESUMABLE_PAUSE_MESSAGE.into())).await),
            Err(e) => return Err(e),
            Ok(()) => {}
        }
        Ok(ToolResult::InputRequired { input_requests: pending.input_requests(), request_state: self.state.to_string() })
    }

    async fn finish(&self, outcome: Outcome) -> ToolResult {
        self.release().await;
        outcome.tool_result()
    }
}

/// `EndCall.outcome`
fn ended_outcome(refusal: &str) -> Outcome {
    let ended = if refusal == "decline" { "declined" } else { "cancelled" };
    Outcome::Failed(format!("The request for input was {ended}."))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_states() {
        let s = RequestState::new("01a2062c-b189-719a-a129-ed5d797f7596");
        let raw = s.to_string();
        assert_eq!(raw.len(), 36 + 1 + 43);
        let p = RequestState::parse(&raw).unwrap();
        assert_eq!(p.verifier(), s.verifier());
        assert_eq!(p.next().token.len(), 64);
        assert!(RequestState::parse("garbage").is_none());
        assert!(RequestState::parse("01a2062c-b189-719a-a129-ed5d797f7596.").is_none());
        assert!(RequestState::parse("{01a2062cb189719aa129ed5d797f7596}.x").is_some());
        // uuid5(thread, verifier) as Python's `uuid.uuid5`
        let k = RequestState { thread_id: py_uuid("01a2062c-b189-719a-a129-ed5d797f7596").unwrap(), token: "t".into() };
        assert_eq!(k.verifier(), hmac_hex("t", b"stored"));
    }

    // The reference serializes tool output with `json_dumpb`.
    #[test]
    fn a_tool_result_writes_nul_as_the_replacement_character() {
        let ToolResult::Complete(r) = Outcome::Completed(json!({"msg": "a\u{0}b"})).tool_result() else { panic!() };
        assert_eq!(r["content"][0]["text"], r#"{"msg":"a\ufffdb"}"#);
        let ToolResult::Complete(r) = Outcome::notice(&[json!({"value": "x\u{0}"})], "m") else { panic!() };
        assert_eq!(r["content"][1]["text"], r#"[{"value":"x\ufffd"}]"#);
    }
}
