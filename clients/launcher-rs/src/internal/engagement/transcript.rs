//! Resolves an engagement to its LangGraph thread and reads the conversation
//! from the thread's state.

use std::time::Duration;

use crate::internal::platform::go::{Context, Error, quote};
use crate::internal::platform::gojson::{self, Node, RawMessage, go_struct};
use crate::internal::platform::http::{HttpClient, Request};

const RUNS_LIMIT: usize = 4 << 20;
const SEARCH_LIMIT: usize = 8 << 20;
const STATE_LIMIT: usize = 32 << 20;

/// One replayable conversation entry.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TranscriptMessage {
    /// The message type as the server stores it, such as `human`, `ai` or `tool`.
    pub role: String,
    pub content: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ThreadState {
    pub thread_id: String,
    pub engagement_name: String,
    pub messages: Vec<TranscriptMessage>,
    pub plan_revision: i64,
    pub has_workflow_plan: bool,
}

go_struct! {
    struct ThreadRow {
        thread_id: String = "ThreadID", "thread_id";
    }
}

go_struct! {
    struct InputRow {
        kwargs: InputArguments = "Kwargs", "kwargs";
    }
}

go_struct! {
    struct InputArguments {
        input: RunInput = "Input", "input";
    }
}

go_struct! {
    struct RunInput {
        engagement_name: String = "EngagementName", "engagement_name";
    }
}

go_struct! {
    struct StateReply {
        values: StateValues = "Values", "values";
    }
}

go_struct! {
    struct StateValues {
        engagement_name: String = "EngagementName", "engagement_name";
        messages: Vec<StateMessage> = "Messages", "messages";
        plan_revision: i64 = "PlanRevision", "plan_revision";
        workflow_snapshot: RawMessage = "WorkflowSnapshot", "workflow_snapshot";
    }
}

go_struct! {
    struct StateMessage = "engagement.rawMessage" {
        kind: String = "Type", "type";
        content: RawMessage = "Content", "content";
    }
}

/// The thread of an engagement name, or an explicit thread id if it exists.
pub fn resolve_thread_id(
    ctx: &Context,
    client: &HttpClient,
    base_url: &str,
    engagement: &str,
) -> Result<String, Error> {
    let engagement = engagement.trim();
    if engagement.is_empty() {
        return Err(Error::new("engagement name or thread id is required"));
    }
    if is_thread_id(engagement) {
        return fetch_thread_state(ctx, client, base_url, engagement).map(|state| state.thread_id);
    }
    let wanted = fold(engagement);
    for id in search_thread_ids(ctx, client, base_url, r#"{"limit": 100}"#)? {
        // An unreadable thread is not the one that was asked for.
        let Ok(state) = fetch_thread_state(ctx, client, base_url, &id) else {
            continue;
        };
        // Plan documents that engagements share can overwrite the name in the
        // state, so the name the newest run was started with comes first.
        let name = match latest_run_engagement_name(ctx, client, base_url, &id) {
            Ok(name) if !name.is_empty() => name,
            _ => state.engagement_name,
        };
        if fold(&name) == wanted {
            return Ok(state.thread_id);
        }
    }
    let name = quote(engagement);
    Err(Error::new(format!("no thread found for engagement {name}")))
}

/// For comparing as `strings.EqualFold` does.
fn fold(text: &str) -> String {
    // A mapping to several characters is no simple folding.
    fn single(c: char, mut mapped: impl ExactSizeIterator<Item = char>) -> char {
        let first = mapped.next().filter(|_| mapped.len() == 0);
        first.unwrap_or(c)
    }
    let upper = text.chars().map(|c| single(c, c.to_uppercase()));
    upper.map(|c| single(c, c.to_lowercase())).collect()
}

/// The engagement name in the newest run's input, empty when it has none.
pub(super) fn latest_run_engagement_name(
    ctx: &Context,
    client: &HttpClient,
    base_url: &str,
    thread_id: &str,
) -> Result<String, Error> {
    let base = base_url.trim_end_matches('/');
    let url = format!("{base}/threads/{thread_id}/runs?limit=1");
    let response = client.send(ctx, &Request::get(url), RUNS_LIMIT)?;
    response.require_ok("run list")?;
    let runs: Vec<InputRow> = response.decode()?;
    let newest = runs.into_iter().next().unwrap_or_default();
    Ok(newest.kwargs.input.engagement_name.trim().to_owned())
}

/// A lower-case UUID. Engagement names may also be hexadecimal with hyphens, so
/// the length and number of hyphens must match.
fn is_thread_id(value: &str) -> bool {
    value.len() == 36
        && value.matches('-').count() == 4
        && value
            .bytes()
            .all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f' | b'-'))
}

/// A thread with a run in progress, or an empty id when every thread is idle.
pub fn find_busy_thread(
    ctx: &Context,
    client: &HttpClient,
    base_url: &str,
) -> Result<String, Error> {
    let query = r#"{"status": "busy", "limit": 1}"#;
    let ids = search_thread_ids(ctx, client, base_url, query)?;
    Ok(ids.into_iter().next().unwrap_or_default())
}

pub(super) fn search_thread_ids(
    ctx: &Context,
    client: &HttpClient,
    base_url: &str,
    query: &str,
) -> Result<Vec<String>, Error> {
    let url = format!("{}/threads/search", base_url.trim_end_matches('/'));
    let request = Request::post(url, query).header("Content-Type", "application/json");
    let response = client
        .send(ctx, &request, SEARCH_LIMIT)
        .map_err(|failure| failure.named("thread search"))?;
    response.require_ok("thread search")?;
    let threads: Vec<ThreadRow> = response
        .decode()
        .map_err(|error| error.wrap("thread search reply"))?;
    let ids = threads.into_iter().map(|thread| thread.thread_id);
    Ok(ids.filter(|id| !id.is_empty()).collect())
}

pub fn fetch_thread_state(
    ctx: &Context,
    client: &HttpClient,
    base_url: &str,
    thread_id: &str,
) -> Result<ThreadState, Error> {
    let base = base_url.trim_end_matches('/');
    let url = format!("{base}/threads/{thread_id}/state");
    let response = client
        .send(ctx, &Request::get(url), STATE_LIMIT)
        .map_err(|failure| failure.named("thread state"))?;
    response.require_ok("thread state")?;
    let reply: StateReply = gojson::unmarshal(response.read_all()?)
        .map_err(|error| error.wrap("thread state reply"))?;
    let values = reply.values;
    // Some graphs store the snapshot as a string and others as an object.
    let snapshot = values.workflow_snapshot.0;
    let messages = values.messages.iter().map(|message| TranscriptMessage {
        role: message.kind.clone(),
        content: message
            .content
            .0
            .as_ref()
            .map_or_else(String::new, rendered),
    });
    Ok(ThreadState {
        thread_id: thread_id.to_owned(),
        engagement_name: values.engagement_name,
        messages: messages.collect(),
        plan_revision: values.plan_revision,
        has_workflow_plan: snapshot.is_some_and(|snapshot| snapshot != Node::Null),
    })
}

/// The text of a message whose content is a string or a list of parts.
fn rendered(content: &Node) -> String {
    match content {
        Node::String(text) => text.clone(),
        Node::Array(parts) if parts.iter().all(is_part) => {
            parts.iter().map(rendered_part).collect()
        }
        _ => String::new(),
    }
}

fn is_part(part: &Node) -> bool {
    matches!(part, Node::Object(_) | Node::Null)
}

fn rendered_part(part: &Node) -> String {
    match string_member(part, "type") {
        Some("text") => string_member(part, "text").unwrap_or_default().to_owned(),
        Some("tool_use") => {
            let name = string_member(part, "name").unwrap_or_default();
            format!("[tool_use: {name}]")
        }
        Some("tool_result") => "[tool_result]".to_owned(),
        _ => String::new(),
    }
}

/// A key of a Go map is exact, and its last value counts.
fn string_member<'a>(part: &'a Node, key: &str) -> Option<&'a str> {
    let Node::Object(members) = part else {
        return None;
    };
    match members.iter().rfind(|(name, _)| name == key)? {
        (_, Node::String(text)) => Some(text),
        _ => None,
    }
}

/// The last `limit` messages, or all of them when it is zero or less. Assistant
/// messages without text, which only call tools, are left out.
pub fn replay_limit(messages: &[TranscriptMessage], limit: i64) -> Vec<TranscriptMessage> {
    let shown =
        |message: &&TranscriptMessage| message.role != "ai" || !message.content.trim().is_empty();
    let mut rendered: Vec<_> = messages.iter().filter(shown).cloned().collect();
    if let Ok(limit @ 1..) = usize::try_from(limit) {
        rendered.drain(..rendered.len().saturating_sub(limit));
    }
    rendered
}

/// Bounded, so that a stalled API cannot hang the CLI.
pub fn default_logs_client() -> HttpClient {
    HttpClient::new(Duration::from_secs(30))
}
