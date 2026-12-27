//! Inventory legacy checkpoints or compare one saved conversation with a thread or run binding.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::env;
use std::net::IpAddr;
use std::process::ExitCode;
use std::time::Duration;

use reqwest::{Client, Method, StatusCode, Url};
use serde::Serialize;
use serde_json::{Value, json};
use uuid::Uuid;

const PAGE_SIZE: usize = 100;
const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ThreadClass {
    Completed,
    Empty,
    Pending,
    Busy,
    Error,
    Malformed,
}

#[derive(Default, Serialize)]
struct AuditSummary {
    total: usize,
    completed: usize,
    empty: usize,
    pending: usize,
    busy: usize,
    error: usize,
    malformed: usize,
    completed_with_unsupported_state: usize,
    unsupported_nonempty_keys: BTreeMap<String, usize>,
    unsupported_empty_keys: BTreeMap<String, usize>,
    migration_supported: bool,
}

impl AuditSummary {
    fn observe(&mut self, class: ThreadClass, state: &Value, target_keys: &BTreeSet<String>) {
        self.total += 1;
        match class {
            ThreadClass::Completed => self.completed += 1,
            ThreadClass::Empty => self.empty += 1,
            ThreadClass::Pending => self.pending += 1,
            ThreadClass::Busy => self.busy += 1,
            ThreadClass::Error => self.error += 1,
            ThreadClass::Malformed => self.malformed += 1,
        }
        let Some(values) = state.get("values").and_then(Value::as_object) else {
            return;
        };
        let mut has_unsupported = false;
        for (key, value) in values {
            if target_keys.contains(key) {
                continue;
            }
            let empty = matches!(value, Value::Null)
                || matches!(value, Value::String(s) if s.is_empty())
                || matches!(value, Value::Array(a) if a.is_empty())
                || matches!(value, Value::Object(o) if o.is_empty());
            if empty {
                *self.unsupported_empty_keys.entry(key.clone()).or_default() += 1;
            } else {
                has_unsupported = true;
                *self
                    .unsupported_nonempty_keys
                    .entry(key.clone())
                    .or_default() += 1;
            }
        }
        if class == ThreadClass::Completed && has_unsupported {
            self.completed_with_unsupported_state += 1;
        }
    }
}

fn classify(thread: &Value, state: &Value) -> ThreadClass {
    let Some(status) = thread.get("status").and_then(Value::as_str) else {
        return ThreadClass::Malformed;
    };
    let Some(next) = state.get("next").and_then(Value::as_array) else {
        return ThreadClass::Malformed;
    };
    let Some(tasks) = state.get("tasks").and_then(Value::as_array) else {
        return ThreadClass::Malformed;
    };
    let Some(interrupts) = state.get("interrupts").and_then(Value::as_array) else {
        return ThreadClass::Malformed;
    };
    let pending = !next.is_empty() || !tasks.is_empty() || !interrupts.is_empty();
    match status {
        "busy" => ThreadClass::Busy,
        "error" => ThreadClass::Error,
        "interrupted" => ThreadClass::Pending,
        "idle" if pending => ThreadClass::Pending,
        "idle"
            if state.get("values").is_some_and(Value::is_object)
                && state
                    .pointer("/checkpoint/checkpoint_id")
                    .and_then(Value::as_str)
                    .is_some_and(|id| !id.is_empty()) =>
        {
            ThreadClass::Completed
        }
        "idle"
            if state
                .get("values")
                .and_then(Value::as_object)
                .is_some_and(serde_json::Map::is_empty) =>
        {
            ThreadClass::Empty
        }
        "idle" if state.get("values").is_none_or(Value::is_null) => ThreadClass::Empty,
        _ => ThreadClass::Malformed,
    }
}

fn next_offset(offset: usize, page: &[Value]) -> Result<Option<usize>, &'static str> {
    if page.len() > PAGE_SIZE {
        return Err("legacy thread search exceeded the requested page size");
    }
    if page.len() < PAGE_SIZE {
        return Ok(None);
    }
    offset
        .checked_add(PAGE_SIZE)
        .map(Some)
        .ok_or("legacy thread search offset overflow")
}

async fn get_json(
    client: &Client,
    method: Method,
    base: &Url,
    path: &str,
    body: Option<Value>,
    label: &str,
) -> Result<Value, String> {
    let url = base
        .join(path)
        .map_err(|_| format!("invalid {label} API path"))?;
    let mut request = client.request(method, url);
    if let Some(body) = body {
        request = request.json(&body);
    }
    let mut response = request
        .send()
        .await
        .map_err(|_| format!("{label} API request failed"))?;
    if response.status() != StatusCode::OK {
        return Err(format!("{label} API returned HTTP {}", response.status()));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| format!("{label} API response failed"))?
    {
        if bytes.len().saturating_add(chunk.len()) > MAX_RESPONSE_BYTES {
            return Err(format!("{label} API response exceeded size limit"));
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).map_err(|_| format!("{label} API returned invalid JSON"))
}

async fn target_state_schema(client: &Client, base: &Url) -> Result<(Uuid, Value), String> {
    let assistants = get_json(
        client,
        Method::POST,
        base,
        "/assistants/search",
        Some(json!({"graph_id":"decepticon", "limit":100})),
        "Quantum assistant search",
    )
    .await?;
    let matching: Vec<&Value> = assistants
        .as_array()
        .ok_or("Quantum assistant search returned the wrong shape")?
        .iter()
        .filter(|assistant| assistant.get("graph_id").and_then(Value::as_str) == Some("decepticon"))
        .collect();
    if matching.len() != 1 {
        return Err("Quantum must expose exactly one decepticon assistant".into());
    }
    let id = matching[0]
        .get("assistant_id")
        .and_then(Value::as_str)
        .ok_or("Quantum assistant has no ID")?;
    let assistant_id = Uuid::parse_str(id).map_err(|_| "Quantum assistant has an invalid ID")?;
    let mut schema = get_json(
        client,
        Method::GET,
        base,
        &format!("/assistants/{id}/schemas"),
        None,
        "Quantum assistant schema",
    )
    .await?;
    let state_schema = schema
        .as_object_mut()
        .and_then(|schema| schema.remove("state_schema"))
        .filter(Value::is_object)
        .ok_or("Quantum assistant has no state schema object")?;
    Ok((assistant_id, state_schema))
}

fn inventory_identity_matches(id: Uuid, current: &Value, state: &Value) -> bool {
    let matches =
        |value: &Value| value.as_str().and_then(|text| Uuid::parse_str(text).ok()) == Some(id);
    matches(&current["thread_id"])
        && state.get("thread_id").is_none_or(&matches)
        && state.pointer("/checkpoint/thread_id").is_none_or(&matches)
}

async fn audit(
    legacy_client: &Client,
    target_client: &Client,
    legacy: &Url,
    target: &Url,
) -> Result<AuditSummary, String> {
    let (assistant_id, state_schema) = target_state_schema(target_client, target).await?;
    let supported_keys = state_schema
        .get("properties")
        .and_then(Value::as_object)
        .ok_or("Quantum assistant has no state schema properties")?
        .keys()
        .cloned()
        .collect();
    let mut seen = HashSet::new();
    let mut summary = AuditSummary::default();
    let mut offset = 0;
    loop {
        let page = get_json(
            legacy_client,
            Method::POST,
            legacy,
            "/threads/search",
            Some(json!({"limit":PAGE_SIZE,"offset":offset})),
            "legacy thread search",
        )
        .await?;
        let page = page
            .as_array()
            .ok_or("legacy thread search returned the wrong shape")?;
        for thread in page {
            let id = thread
                .get("thread_id")
                .and_then(Value::as_str)
                .ok_or("legacy thread has no ID")?;
            let parsed_id = Uuid::parse_str(id).map_err(|_| "legacy thread has an invalid ID")?;
            let updated_at = thread
                .get("updated_at")
                .and_then(Value::as_str)
                .ok_or("legacy thread has no update timestamp")?;
            if !seen.insert(parsed_id) {
                return Err("legacy thread search changed during pagination".into());
            }
            let state = get_json(
                legacy_client,
                Method::GET,
                legacy,
                &format!("/threads/{id}/state"),
                None,
                "legacy thread state",
            )
            .await?;
            let current = get_json(
                legacy_client,
                Method::GET,
                legacy,
                &format!("/threads/{id}"),
                None,
                "legacy thread recheck",
            )
            .await?;
            if !inventory_identity_matches(parsed_id, &current, &state)
                || current.get("status") != thread.get("status")
                || current.get("updated_at").and_then(Value::as_str) != Some(updated_at)
            {
                return Err("legacy thread changed during audit".into());
            }
            summary.observe(classify(thread, &state), &state, &supported_keys);
        }
        match next_offset(offset, page)? {
            Some(next) => offset = next,
            None => {
                let (current_assistant_id, current_state_schema) =
                    target_state_schema(target_client, target).await?;
                if current_assistant_id != assistant_id {
                    return Err("Quantum assistant changed during audit".into());
                }
                if current_state_schema != state_schema {
                    return Err("Quantum assistant schema changed during audit".into());
                }
                return Ok(summary);
            }
        }
    }
}

fn audit_client_builder() -> reqwest::ClientBuilder {
    Client::builder()
        .timeout(Duration::from_secs(20))
        .redirect(reqwest::redirect::Policy::none())
}

fn audit_client() -> Result<Client, reqwest::Error> {
    audit_client_builder().build()
}

fn target_client() -> Result<Client, reqwest::Error> {
    decepticon_quantum_runtime::api_auth::with_client_token(audit_client_builder()).build()
}

fn loopback_origin(input: &str) -> Option<Url> {
    let (scheme, authority) = input.strip_suffix('/').unwrap_or(input).split_once("://")?;
    if !matches!(scheme.to_ascii_lowercase().as_str(), "http" | "https")
        || authority.contains(['@', '/', '\\', '?', '#'])
        || authority
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return None;
    }
    let host = if let Some(ipv6) = authority.strip_prefix('[') {
        ipv6.split_once(']')?.0
    } else {
        authority.split(':').next()?
    };
    if !host.parse::<IpAddr>().ok()?.is_loopback() {
        return None;
    }
    Url::parse(input).ok()
}

fn nonblank(value: &Value) -> Option<&str> {
    value.as_str().filter(|s| !s.trim().is_empty())
}

fn optional_binding<'a>(object: &'a Value, key: &str) -> Result<Option<&'a str>, &'static str> {
    object
        .get(key)
        .map(|value| nonblank(value).ok_or("session scope is malformed"))
        .transpose()
}

const UNSUPPORTED_SESSION: &str =
    "unsupported saved session: missing thread binding or verifiable saved run";

#[derive(PartialEq, Eq)]
struct SessionScope {
    engagement: String,
    workspace: String,
    title: Option<String>,
    assistant: String,
    historical_run: Option<(Uuid, Uuid)>,
}

#[derive(PartialEq)]
struct SessionSnapshot {
    thread: Value,
    state: Value,
    scope: SessionScope,
    run: Option<Value>,
}

fn session_scope(thread: &Value, state: &Value) -> Result<Option<SessionScope>, &'static str> {
    let metadata = &thread["metadata"];
    let engagement = optional_binding(metadata, "engagement_name")?;
    let workspace = optional_binding(metadata, "workspace_path")?;
    let assistant = optional_binding(metadata, "assistantId")?;
    let legacy_assistant = optional_binding(metadata, "decepticon_assistant")?;
    // Before #1564 the CLI and MCP only passed scope when creating the run.
    // A partial application binding must not fall back to the run.
    if (engagement, workspace, assistant, legacy_assistant) == (None, None, None, None) {
        return Ok(None);
    }
    let title = optional_binding(metadata, "title")?;
    let (Some(engagement), Some(workspace), Some(assistant)) =
        (engagement, workspace, assistant.or(legacy_assistant))
    else {
        return Err(UNSUPPORTED_SESSION);
    };
    for (key, expected) in [
        ("engagement_name", Some(engagement)),
        ("workspace_path", Some(workspace)),
        ("assistantId", Some(assistant)),
        ("decepticon_assistant", Some(assistant)),
        ("title", title),
    ] {
        for source in [metadata, &state["values"], &state["metadata"]] {
            if let Some(actual) = optional_binding(source, key)?
                && Some(actual) != expected
            {
                return Err("session scope has conflicting bindings");
            }
        }
    }
    Ok(Some(SessionScope {
        engagement: engagement.to_owned(),
        workspace: workspace.to_owned(),
        title: title.map(str::to_owned),
        assistant: assistant.to_owned(),
        historical_run: None,
    }))
}

fn saved_uuid(value: &Value) -> Option<Uuid> {
    Uuid::parse_str(value.as_str()?)
        .ok()
        .filter(|id| !id.is_nil())
}

fn run_scope(thread: &Value, state: &Value, run: &Value, run_id: Uuid) -> Option<SessionScope> {
    let thread_id = saved_uuid(&thread["thread_id"])?;
    let thread_metadata = &thread["metadata"];
    let state_metadata = &state["metadata"];
    let values = &state["values"];
    let graph = nonblank(&state_metadata["graph_id"])?;
    let assistant = saved_uuid(&run["assistant_id"])?;
    let engagement = nonblank(&values["engagement_name"])?;
    let workspace = nonblank(&values["workspace_path"])?;
    let title = optional_binding(thread_metadata, "title").ok()?;
    let input = &run["kwargs"]["input"];
    let config = &run["kwargs"]["config"];
    let configurable = &config["configurable"];

    // The latest checkpoint must identify the successful run on this exact thread.
    if run["status"] != "success" || configurable["graph_id"] != graph {
        return None;
    }
    let ids = [
        ("thread_id", thread_id),
        ("run_id", run_id),
        ("assistant_id", assistant),
    ];
    for (key, expected) in ids {
        if saved_uuid(&run[key])? != expected || saved_uuid(&state_metadata[key])? != expected {
            return None;
        }
    }
    for source in [input, configurable, state_metadata] {
        if source["engagement_name"] != engagement || source["workspace_path"] != workspace {
            return None;
        }
    }
    // Reject other recorded bindings that disagree with the checkpoint or run.
    for source in [
        thread_metadata,
        state_metadata,
        values,
        input,
        configurable,
        &run["metadata"],
        &config["metadata"],
    ] {
        for (key, expected) in ids {
            if let Some(value) = source.get(key)
                && saved_uuid(value)? != expected
            {
                return None;
            }
        }
        for (key, expected) in [
            ("graph_id", Some(graph)),
            ("engagement_name", Some(engagement)),
            ("workspace_path", Some(workspace)),
            ("title", title),
        ] {
            if let Some(actual) = optional_binding(source, key).ok()?
                && Some(actual) != expected
            {
                return None;
            }
        }
        for alias in ["assistantId", "decepticon_assistant"] {
            if let Some(value) = source.get(alias)
                && value.as_str() != Some(graph)
                && saved_uuid(value) != Some(assistant)
            {
                return None;
            }
        }
    }
    Some(SessionScope {
        engagement: engagement.to_owned(),
        workspace: workspace.to_owned(),
        title: title.map(str::to_owned),
        assistant: graph.to_owned(),
        historical_run: Some((assistant, run_id)),
    })
}

fn message_role(value: &Value) -> Option<&'static str> {
    match value.as_str()? {
        "human" | "user" => Some("user"),
        "ai" | "assistant" => Some("assistant"),
        "system" => Some("system"),
        "developer" => Some("developer"),
        "tool" => Some("tool"),
        "function" => Some("function"),
        _ => None,
    }
}

// None means malformed. Opaque blocks are retained for exact comparison.
fn message_has_text(message: &Value, role: &str) -> Option<bool> {
    match message.get("content")? {
        Value::String(text) if !text.trim().is_empty() => Some(true),
        Value::Array(parts) if !parts.is_empty() => {
            let mut visible = false;
            for part in parts {
                let text = if let Some(text) = part.as_str() {
                    text
                } else if nonblank(&part["type"])? == "text" {
                    part["text"].as_str()?
                } else {
                    continue;
                };
                visible |= !text.trim().is_empty();
            }
            Some(visible)
        }
        Value::String(_) | Value::Array(_) | Value::Null => {
            let calls = message["tool_calls"]
                .as_array()
                .is_some_and(|items| !items.is_empty() && items.iter().all(Value::is_object));
            (role == "tool" || (role == "assistant" && calls)).then_some(false)
        }
        _ => None,
    }
}

fn readable_conversation(messages: &[Value]) -> bool {
    let mut visible = false;
    for message in messages {
        let Some(role) = message_role(message.get("type").unwrap_or(&message["role"])) else {
            return false;
        };
        if message
            .get("role")
            .is_some_and(|v| message_role(v) != Some(role))
        {
            return false;
        }
        let Some(text) = message_has_text(message, role) else {
            return false;
        };
        let internal = message["additional_kwargs"]["decepticon_internal"].as_bool() == Some(true);
        visible |= text && !internal && matches!(role, "user" | "assistant");
    }
    visible
}

fn check_snapshot(thread: &Value, state: &Value, id: Uuid) -> Result<(), &'static str> {
    let matches_id =
        |value: &Value| value.as_str().and_then(|s| Uuid::parse_str(s).ok()) == Some(id);
    if !matches_id(&thread["thread_id"])
        || !matches_id(&state["checkpoint"]["thread_id"])
        || state
            .get("thread_id")
            .is_some_and(|value| !matches_id(value))
    {
        return Err("saved session identity mismatch");
    }
    let checkpoint = &state["checkpoint"]["checkpoint_id"];
    if classify(thread, state) != ThreadClass::Completed
        || nonblank(checkpoint).is_none()
        || state
            .get("checkpoint_id")
            .is_some_and(|id| id != checkpoint)
    {
        return Err("saved session is not complete");
    }
    for timestamp in std::iter::once(&thread["updated_at"]).chain(state.get("updated_at")) {
        if timestamp
            .as_str()
            .is_none_or(|v| chrono::DateTime::parse_from_rfc3339(v).is_err())
        {
            return Err("saved session has an invalid update timestamp");
        }
    }
    Ok(())
}

async fn verify_saved_session(legacy: &str, target: &str, id: &str) -> Result<Value, String> {
    let id = Uuid::parse_str(id).map_err(|_| "invalid session UUID")?;
    let (Some(legacy), Some(target)) = (loopback_origin(legacy), loopback_origin(target)) else {
        return Err("session verification requires HTTP or HTTPS loopback IP origins".into());
    };
    if legacy.origin() == target.origin() {
        return Err("session verification requires distinct origins".into());
    }
    let legacy_client = audit_client_builder()
        .no_proxy()
        .build()
        .map_err(|_| "cannot initialize session verification client")?;
    let target_client =
        decepticon_quantum_runtime::api_auth::with_client_token(audit_client_builder().no_proxy())
            .build()
            .map_err(|_| "cannot initialize session verification client")?;
    let thread_path = format!("/threads/{id}");
    let state_path = format!("{thread_path}/state");
    let read = async |client: &Client, base: &Url, label: &str| {
        let thread = get_json(client, Method::GET, base, &thread_path, None, label).await?;
        let state = get_json(client, Method::GET, base, &state_path, None, label).await?;
        check_snapshot(&thread, &state, id).map_err(|cause| format!("{label}: {cause}"))?;
        let (scope, run) = if let Some(scope) = session_scope(&thread, &state)? {
            (scope, None)
        } else {
            let run_id = saved_uuid(&state["metadata"]["run_id"]).ok_or(UNSUPPORTED_SESSION)?;
            let run_path = format!("{thread_path}/runs/{run_id}");
            let run = get_json(client, Method::GET, base, &run_path, None, label)
                .await
                .map_err(|error| format!("cannot verify saved run: {error}"))?;
            let scope = run_scope(&thread, &state, &run, run_id).ok_or(UNSUPPORTED_SESSION)?;
            (scope, Some(run))
        };
        Ok::<_, String>(SessionSnapshot {
            thread,
            state,
            scope,
            run,
        })
    };
    let original = read(&legacy_client, &legacy, "legacy session").await?;
    let upgraded = read(&target_client, &target, "Quantum session").await?;
    // Detect changes between the first and second reads from either server.
    if read(&legacy_client, &legacy, "legacy session").await? != original
        || read(&target_client, &target, "Quantum session").await? != upgraded
    {
        return Err("saved session changed while reading".into());
    }
    if original.scope != upgraded.scope {
        return Err("saved session scope mismatch".into());
    }
    // Preserve message order and metadata, including fields hidden by the transcript view.
    let legacy_messages = &original.state["values"]["messages"];
    let target_messages = &upgraded.state["values"]["messages"];
    if !legacy_messages
        .as_array()
        .is_some_and(|messages| readable_conversation(messages))
    {
        return Err("saved session messages are empty or malformed".into());
    }
    if legacy_messages != target_messages {
        return Err("saved session messages differ".into());
    }
    Ok(json!({"saved_session_verified": true, "migration_supported": false}))
}

#[tokio::main]
async fn main() -> ExitCode {
    let Ok(args) = env::args_os()
        .skip(1)
        .map(|a| a.into_string())
        .collect::<Result<Vec<_>, _>>()
    else {
        eprintln!("arguments must be valid UTF-8");
        return ExitCode::FAILURE;
    };
    if let [legacy, target, flag, id] = args.as_slice()
        && flag == "--verify-session"
    {
        return match verify_saved_session(legacy, target, id).await {
            Ok(report) => {
                println!("{report}");
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("{error}");
                ExitCode::FAILURE
            }
        };
    }
    let [legacy, target] = args.as_slice() else {
        eprintln!(
            "usage: legacy_checkpoint_audit <legacy-api-url> <quantum-api-url> [--verify-session <thread-uuid>]"
        );
        return ExitCode::FAILURE;
    };
    run_inventory(legacy, target).await
}

async fn run_inventory(legacy: &str, target: &str) -> ExitCode {
    let (Ok(legacy), Some(target)) = (Url::parse(legacy), loopback_origin(target)) else {
        eprintln!("legacy must be an absolute URL and Quantum target must be a loopback IP origin");
        return ExitCode::FAILURE;
    };
    if !matches!(legacy.scheme(), "http" | "https") {
        eprintln!("legacy API address must use HTTP or HTTPS");
        return ExitCode::FAILURE;
    }
    let (legacy_client, target_client) = match (audit_client(), target_client()) {
        (Ok(legacy_client), Ok(target_client)) => (legacy_client, target_client),
        _ => {
            eprintln!("cannot initialize HTTP client");
            return ExitCode::FAILURE;
        }
    };
    match audit(&legacy_client, &target_client, &legacy, &target).await {
        Ok(summary) => match serde_json::to_string_pretty(&summary) {
            Ok(report) => {
                println!("{report}");
                ExitCode::SUCCESS
            }
            Err(_) => {
                eprintln!("cannot serialize audit summary");
                ExitCode::FAILURE
            }
        },
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Json, Router,
        extract::Path,
        http::{HeaderMap, StatusCode as AxumStatus},
        routing::{get, post},
    };
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    const SESSION_ID: &str = "d9ab260e-72cc-4e35-bc36-657e09688d23";
    const RUN_ID: &str = "c913bc83-257f-4919-a1bb-201982fa5432";
    const ASSISTANT_ID: &str = "74810600-7319-50f3-9e36-bd81f54be32b";
    const UNBOUND: &str =
        "unsupported saved session: missing thread binding or verifiable saved run";
    type Fixture = (Value, Value, Option<Value>);

    #[tokio::test]
    async fn inventory_never_sends_quantum_token_to_legacy_source() {
        let legacy_auth_seen = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&legacy_auth_seen);
        let legacy_app = Router::new().route(
            "/threads/search",
            post(move |headers: HeaderMap| {
                let seen = Arc::clone(&seen);
                async move {
                    if headers.contains_key("x-api-key") {
                        seen.fetch_add(1, Ordering::Relaxed);
                    }
                    Json(json!([]))
                }
            }),
        );
        let target_auth_seen = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&target_auth_seen);
        let target_app = Router::new()
            .route(
                "/assistants/search",
                post(move |headers: HeaderMap| {
                    let seen = Arc::clone(&seen);
                    async move {
                        if headers.get("x-api-key").and_then(|v| v.to_str().ok())
                            == Some("fixture-token")
                        {
                            seen.fetch_add(1, Ordering::Relaxed);
                        }
                        Json(json!([{"assistant_id": ASSISTANT_ID, "graph_id": "decepticon"}]))
                    }
                }),
            )
            .route(
                "/assistants/{id}/schemas",
                get(|| async { Json(json!({"state_schema": {"properties": {"messages": {}}}})) }),
            );
        let legacy_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let legacy_url =
            Url::parse(&format!("http://{}", legacy_listener.local_addr().unwrap())).unwrap();
        let target_url =
            Url::parse(&format!("http://{}", target_listener.local_addr().unwrap())).unwrap();
        let legacy_server =
            tokio::spawn(async move { axum::serve(legacy_listener, legacy_app).await.unwrap() });
        let target_server =
            tokio::spawn(async move { axum::serve(target_listener, target_app).await.unwrap() });
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            "x-api-key",
            reqwest::header::HeaderValue::from_static("fixture-token"),
        );
        let target_client = audit_client_builder()
            .default_headers(headers)
            .build()
            .unwrap();
        let summary = audit(
            &audit_client().unwrap(),
            &target_client,
            &legacy_url,
            &target_url,
        )
        .await
        .unwrap();
        legacy_server.abort();
        target_server.abort();
        assert_eq!(summary.total, 0);
        assert_eq!(legacy_auth_seen.load(Ordering::Relaxed), 0);
        assert_eq!(target_auth_seen.load(Ordering::Relaxed), 2);
    }

    fn saved_fixture() -> Fixture {
        (
            json!({
                "thread_id": SESSION_ID, "status": "idle", "updated_at": "2026-12-08T00:00:00Z",
                "metadata": {"engagement_name": "fixture engagement", "workspace_path": "/fixture",
                             "assistantId": "decepticon", "title": "fixture title"}
            }),
            json!({
                "next": [], "tasks": [], "interrupts": [],
                "checkpoint": {"thread_id": SESSION_ID, "checkpoint_id": "checkpoint-1"},
                "checkpoint_id": "checkpoint-1",
                "values": {"engagement_name": "fixture engagement", "workspace_path": "/fixture",
                           "messages": [{"type": "human", "content": "fixture question"},
                                        {"role": "assistant", "content": [{"type": "text", "text": "fixture answer"}]}]}
            }),
            None,
        )
    }

    // Before #1564 the CLI and MCP supplied scope to the run, not to threads.create.
    fn historical_fixture(assistant: &str) -> Fixture {
        let (mut thread, mut state, _) = saved_fixture();
        thread["metadata"] = json!({"graph_id": "decepticon", "assistant_id": assistant});
        let scope = json!({"engagement_name": "fixture engagement", "workspace_path": "/fixture"});
        let mut config = scope.clone();
        config["graph_id"] = json!("decepticon");
        config["assistant_id"] = json!(assistant);
        config["thread_id"] = json!(SESSION_ID);
        config["run_id"] = json!(RUN_ID);
        state["metadata"] = config.clone();
        let run = json!({
            "run_id": RUN_ID, "thread_id": SESSION_ID, "assistant_id": assistant, "status": "success",
            "metadata": {"assistant_id": assistant, "graph_id": "decepticon"},
            "kwargs": {"input": scope, "config": {"configurable": config}}
        });
        (thread, state, Some(run))
    }

    async fn fixture_server(
        first: Fixture,
        second: Fixture,
    ) -> (String, tokio::task::JoinHandle<()>, Arc<AtomicUsize>) {
        let reads = Arc::new(AtomicUsize::new(0));
        let server_reads = Arc::clone(&reads);
        let mut replies = BTreeMap::<String, std::collections::VecDeque<Value>>::new();
        for (thread, state, run) in [first, second] {
            for (suffix, response) in [
                (String::new(), Some(thread)),
                ("/state".into(), Some(state)),
                (format!("/runs/{RUN_ID}"), run),
            ] {
                if let Some(response) = response {
                    replies
                        .entry(format!("/threads/{SESSION_ID}{suffix}"))
                        .or_default()
                        .push_back(response);
                }
            }
        }
        let replies = Arc::new(std::sync::Mutex::new(replies));
        let app =
            Router::new().fallback(move |method: axum::http::Method, uri: axum::http::Uri| {
                let replies = Arc::clone(&replies);
                let server_reads = Arc::clone(&server_reads);
                async move {
                    assert_eq!(method, axum::http::Method::GET);
                    assert!(uri.query().is_none());
                    server_reads.fetch_add(1, Ordering::Relaxed);
                    let response = replies
                        .lock()
                        .unwrap()
                        .get_mut(uri.path())
                        .and_then(|queue| queue.pop_front())
                        .expect("unexpected session read");
                    let status = if response.is_null() {
                        AxumStatus::NOT_FOUND
                    } else {
                        AxumStatus::OK
                    };
                    (status, Json(response))
                }
            });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (address, server, reads)
    }

    async fn compare_fixtures(
        legacy: Fixture,
        target: Fixture,
        target_reread: Fixture,
    ) -> (Result<Value, String>, usize, usize) {
        let (legacy_url, legacy_server, legacy_reads) =
            fixture_server(legacy.clone(), legacy).await;
        let (target_url, target_server, target_reads) = fixture_server(target, target_reread).await;
        let result =
            verify_saved_session(&legacy_url, &target_url, &SESSION_ID.to_uppercase()).await;
        legacy_server.abort();
        target_server.abort();
        (
            result,
            legacy_reads.load(Ordering::Relaxed),
            target_reads.load(Ordering::Relaxed),
        )
    }

    #[test]
    fn saved_session_accepts_only_bare_loopback_ip_origins() {
        for valid in ["http://127.0.0.2:3000/", "https://[::1]:3000"] {
            assert!(loopback_origin(valid).is_some(), "{valid}");
        }
        for invalid in [
            "file://127.0.0.1",
            "http://localhost",
            "http://127.1",
            "http://192.0.2.1",
            "http://[::2]",
            "http://@127.0.0.1",
            "http://name:pass@127.0.0.1",
            "http://127.0.0.1//",
            "http://127.0.0.1/.",
            "http://127.0.0.1/?",
            "http://127.0.0.1/#",
        ] {
            assert!(loopback_origin(invalid).is_none(), "{invalid}");
        }
    }

    #[tokio::test]
    async fn saved_session_rejects_same_origin_and_invalid_uuid() {
        let (url, server, reads) = fixture_server(saved_fixture(), saved_fixture()).await;
        let equivalent = format!("{url}/");
        assert_eq!(
            verify_saved_session(&url, &equivalent, SESSION_ID)
                .await
                .unwrap_err(),
            "session verification requires distinct origins"
        );
        assert_eq!(
            verify_saved_session(&url, &url, "private invalid input")
                .await
                .unwrap_err(),
            "invalid session UUID"
        );
        assert_eq!(reads.load(Ordering::Relaxed), 0);
        server.abort();
    }

    #[tokio::test]
    async fn saved_session_reports_only_preservation_after_two_stable_reads() {
        let legacy = saved_fixture();
        let mut target = legacy.clone();
        let metadata = target.0["metadata"].as_object_mut().unwrap();
        let assistant = metadata.remove("assistantId").unwrap();
        metadata.insert("decepticon_assistant".into(), assistant);
        target.0["updated_at"] = json!("2026-12-09T00:00:00Z");
        target.1["checkpoint"]["checkpoint_id"] = json!("checkpoint-2");
        target.1["checkpoint_id"] = json!("checkpoint-2");
        let (result, legacy_reads, target_reads) =
            compare_fixtures(legacy, target.clone(), target).await;
        assert_eq!(
            result.unwrap(),
            json!({"saved_session_verified":true,"migration_supported":false})
        );
        assert_eq!((legacy_reads, target_reads), (4, 4));
    }

    #[tokio::test]
    async fn saved_session_rejects_unbound_thread_metadata() {
        let bound = saved_fixture();
        let mut graph_only = bound.clone();
        graph_only.0["metadata"] = json!({"graph_id": "decepticon"});
        let mut empty_metadata = bound.clone();
        empty_metadata.0["metadata"] = json!({});
        let mut partial = historical_fixture(ASSISTANT_ID);
        partial.0["metadata"]["engagement_name"] = json!("fixture engagement");
        let mut invalid_id = graph_only.clone();
        invalid_id.1["metadata"] = json!({"run_id": "../../another-thread"});

        for (case, original, target) in [
            ("partial binding", partial.clone(), partial),
            ("invalid run id", invalid_id, bound.clone()),
            ("original unbound", graph_only.clone(), bound.clone()),
            ("target unbound", bound, empty_metadata.clone()),
            ("both unbound", graph_only, empty_metadata),
        ] {
            let (result, _, _) = compare_fixtures(original, target.clone(), target).await;
            assert_eq!(result.unwrap_err(), UNBOUND, "{case}");
        }
    }

    #[tokio::test]
    async fn pre_1564_sessions_require_the_same_successful_run_and_scope() {
        let saved = historical_fixture(ASSISTANT_ID);
        let (result, left, right) =
            compare_fixtures(saved.clone(), saved.clone(), saved.clone()).await;
        assert_eq!(
            result.unwrap(),
            json!({"saved_session_verified":true,"migration_supported":false})
        );
        assert_eq!((left, right), (6, 6));

        let other = historical_fixture("384c24ef-e783-5b44-8395-607e9d4ba152");
        let (result, _, _) = compare_fixtures(saved.clone(), other.clone(), other).await;
        assert_eq!(result.unwrap_err(), "saved session scope mismatch");

        // Matching copies of an inconsistent run are still unverifiable.
        for (pointer, value) in [
            ("/status", json!("error")),
            ("/run_id", json!(SESSION_ID)),
            ("/assistant_id", json!(SESSION_ID)),
            ("/thread_id", json!(RUN_ID)),
            ("/metadata/graph_id", json!("other")),
            ("/kwargs/input/workspace_path", json!("/different")),
            (
                "/kwargs/config/configurable/engagement_name",
                json!("different"),
            ),
            ("", Value::Null),
        ] {
            let mut invalid = saved.clone();
            *invalid.2.as_mut().unwrap().pointer_mut(pointer).unwrap() = value;
            let (result, _, _) = compare_fixtures(invalid.clone(), invalid.clone(), invalid).await;
            let expected = if pointer.is_empty() {
                "cannot verify saved run: legacy session API returned HTTP 404 Not Found"
            } else {
                UNBOUND
            };
            assert_eq!(result.unwrap_err(), expected, "run field {pointer}");
        }

        let mut changed = saved.clone();
        changed.2.as_mut().unwrap()["updated_at"] = json!("2026-12-09T00:00:00Z");
        let (result, _, _) = compare_fixtures(saved.clone(), saved, changed).await;
        assert_eq!(result.unwrap_err(), "saved session changed while reading");
    }

    #[tokio::test]
    async fn identical_historical_checkpoints_must_agree_with_the_saved_run() {
        for (in_thread, pointer, value) in [
            (true, "/metadata/assistant_id", json!(SESSION_ID)),
            (false, "/metadata/assistant_id", json!(SESSION_ID)),
            (false, "/metadata/workspace_path", json!("/different")),
            (false, "/values/engagement_name", json!("different")),
        ] {
            let mut saved = historical_fixture(ASSISTANT_ID);
            let record = if in_thread {
                &mut saved.0
            } else {
                &mut saved.1
            };
            *record.pointer_mut(pointer).unwrap() = value;
            let (result, _, _) = compare_fixtures(saved.clone(), saved.clone(), saved).await;
            assert_eq!(
                result.unwrap_err(),
                UNBOUND,
                "thread={in_thread}, {pointer}"
            );
        }
    }

    #[tokio::test]
    async fn internal_messages_must_match_but_do_not_make_a_conversation_visible() {
        let mut saved = saved_fixture();
        saved.1["values"]["messages"] = json!([
            {"type":"human","content":"hidden note","additional_kwargs":{"decepticon_internal":true}},
            {"type":"ai","content":"reply","additional_kwargs":{"decepticon_internal":true}}
        ]);
        let (result, _, _) = compare_fixtures(saved.clone(), saved.clone(), saved.clone()).await;
        assert_eq!(
            result.unwrap_err(),
            "saved session messages are empty or malformed"
        );

        saved.1["values"]["messages"][1]["additional_kwargs"]["decepticon_internal"] = json!(false);
        let (result, _, _) = compare_fixtures(saved.clone(), saved.clone(), saved.clone()).await;
        assert_eq!(result.unwrap()["saved_session_verified"], true);

        let mut changed = saved.clone();
        changed.1["values"]["messages"][0]["content"] = json!("edited note");
        let (result, _, _) = compare_fixtures(saved, changed.clone(), changed).await;
        assert_eq!(result.unwrap_err(), "saved session messages differ");
    }

    #[tokio::test]
    async fn saved_session_preserves_structured_records_and_unknown_assistant_names() {
        let mut saved = saved_fixture();
        saved.0["metadata"]["assistantId"] = json!("archived-assistant");
        saved.1["values"]["messages"] = json!([
            {"type":"human", "content":"A calendar entry"},
            {"type":"ai", "content":"", "tool_calls":[{"id":"a","name":"fixture","args":{}}]},
            {"type":"tool", "tool_call_id":"a", "content":""},
            {"type":"ai", "content":[{"type":"text","text":"Note"},
                {"type":"tool_use","id":"b","name":"fixture","input":{}}]},
            {"type":"tool", "tool_call_id":"b", "content":"date"}
        ]);
        let (result, _, _) = compare_fixtures(saved.clone(), saved.clone(), saved.clone()).await;
        assert_eq!(result.unwrap()["saved_session_verified"], true);
        let mut changed = saved.clone();
        changed.1["values"]["messages"][4]["content"] = json!("different");
        let (result, _, _) = compare_fixtures(saved, changed.clone(), changed).await;
        assert_eq!(result.unwrap_err(), "saved session messages differ");
    }

    #[tokio::test]
    async fn saved_session_rejects_loss_identity_or_scope_mismatch() {
        let original = saved_fixture();
        let changed = "saved session messages differ";
        let identity = "Quantum session: saved session identity mismatch";
        let incomplete = "Quantum session: saved session is not complete";
        let scope = "saved session scope mismatch";
        let conflict = "session scope has conflicting bindings";
        let malformed = "session scope is malformed";
        let invalid_time = "Quantum session: saved session has an invalid update timestamp";
        let missing = "Quantum session API returned HTTP 404 Not Found";
        for (in_thread, pointer, replacement, expected) in [
            (false, "/values/messages", json!([]), changed),
            (
                false,
                "/values/messages/0/content",
                json!("changed"),
                changed,
            ),
            (false, "/values/messages/0/type", json!("ai"), changed),
            (true, "/thread_id", json!(Uuid::nil()), identity),
            (false, "/checkpoint/thread_id", json!(Uuid::nil()), identity),
            (false, "/checkpoint_id", json!("different"), incomplete),
            (true, "/metadata/title", json!("changed"), scope),
            (true, "/metadata/assistantId", json!("autobot"), scope),
            (
                false,
                "/values/workspace_path",
                json!("/different"),
                conflict,
            ),
            (true, "/metadata/engagement_name", json!(" "), malformed),
            (true, "/updated_at", json!("not a timestamp"), invalid_time),
            (true, "/status", json!("busy"), incomplete),
            (false, "/next", json!(["pending"]), incomplete),
            (false, "", Value::Null, missing),
        ] {
            let mut target = original.clone();
            let response = if in_thread {
                &mut target.0
            } else {
                &mut target.1
            };
            *response.pointer_mut(pointer).unwrap() = replacement;
            let (result, _, _) = compare_fixtures(original.clone(), target.clone(), target).await;
            assert_eq!(result.unwrap_err(), expected, "change at {pointer}");
        }
        let mut reordered = original.clone();
        reordered.1["values"]["messages"]
            .as_array_mut()
            .unwrap()
            .reverse();
        let (result, _, _) = compare_fixtures(original, reordered.clone(), reordered).await;
        assert_eq!(result.unwrap_err(), "saved session messages differ");
    }

    #[tokio::test]
    async fn saved_session_rejects_identical_empty_or_malformed_messages_and_conflicting_aliases() {
        for malformed in [
            json!([]),
            json!([null]),
            json!([{"role":"system","content":"instructions only"}]),
            json!([{"content":"text"}]),
            json!([{"role":"assistant","type":"human","content":"text"}]),
            json!([{"role":"user","content":" "}]),
            json!([{"role":"user","content":[{"type":"text","text":""}]}]),
        ] {
            let mut fixture = saved_fixture();
            fixture.1["values"]["messages"] = malformed;
            let (result, _, _) = compare_fixtures(fixture.clone(), fixture.clone(), fixture).await;
            assert_eq!(
                result.unwrap_err(),
                "saved session messages are empty or malformed"
            );
        }
        let mut fixture = saved_fixture();
        fixture.0["metadata"]["decepticon_assistant"] = json!("autobot");
        let (result, _, _) = compare_fixtures(fixture.clone(), fixture.clone(), fixture).await;
        assert_eq!(
            result.unwrap_err(),
            "session scope has conflicting bindings"
        );
    }

    #[tokio::test]
    async fn saved_session_rejects_changed_thread_or_state_on_reread() {
        let initial = saved_fixture();
        let mut changed_thread = initial.clone();
        changed_thread.0["updated_at"] = json!("2026-12-08T00:00:01Z");
        let mut changed_state = initial.clone();
        changed_state.1["values"]["messages"][0]["content"] = json!("changed");
        for changed in [changed_thread, changed_state] {
            let (result, _, _) = compare_fixtures(initial.clone(), initial.clone(), changed).await;
            assert_eq!(result.unwrap_err(), "saved session changed while reading");
        }
    }

    fn target() -> BTreeSet<String> {
        ["messages".to_owned()].into()
    }

    #[test]
    fn classifies_completed_and_pending_snapshots_without_losing_flags() {
        let idle = json!({"status":"idle"});
        let completed = json!({"next":[],"tasks":[],"interrupts":[],"checkpoint":{"checkpoint_id":"checkpoint-1"},"values":{"messages":[],"authorization_confirmed":false,"search_state":{}}});
        let pending = json!({"next":["tool"],"tasks":[{"name":"tool"}],"interrupts":[{"value":"approval"}],"values":{"messages":[]}});
        assert_eq!(classify(&idle, &completed), ThreadClass::Completed);
        assert_eq!(classify(&idle, &pending), ThreadClass::Pending);
        let mut summary = AuditSummary::default();
        summary.observe(ThreadClass::Completed, &completed, &target());
        assert_eq!(summary.completed_with_unsupported_state, 1);
        assert_eq!(
            summary.unsupported_nonempty_keys["authorization_confirmed"],
            1
        );
        assert_eq!(summary.unsupported_empty_keys["search_state"], 1);
    }

    #[test]
    fn classifies_busy_error_empty_and_malformed() {
        let state = json!({"next":[],"tasks":[],"interrupts":[],"values":null});
        assert_eq!(
            classify(&json!({"status":"busy"}), &state),
            ThreadClass::Busy
        );
        assert_eq!(
            classify(&json!({"status":"error"}), &state),
            ThreadClass::Error
        );
        assert_eq!(
            classify(&json!({"status":"idle"}), &state),
            ThreadClass::Empty
        );
        assert_eq!(
            classify(
                &json!({"status":"idle"}),
                &json!({"next":[],"tasks":[],"interrupts":[],"values":{"messages":[{"content":"orphan"}]}})
            ),
            ThreadClass::Malformed
        );
        assert_eq!(
            classify(&json!({"status":"idle"}), &json!({})),
            ThreadClass::Malformed
        );
    }

    #[test]
    fn inventory_rejects_foreign_or_malformed_recheck_and_checkpoint_identities() {
        let id = Uuid::parse_str(SESSION_ID).unwrap();
        let current = json!({"thread_id": SESSION_ID.to_uppercase()});
        let state = json!({"thread_id": SESSION_ID, "checkpoint": {"thread_id": SESSION_ID}});
        assert!(inventory_identity_matches(id, &current, &state));
        assert!(inventory_identity_matches(id, &current, &json!({})));

        let mut foreign = current.clone();
        foreign["thread_id"] = json!(RUN_ID);
        assert!(!inventory_identity_matches(id, &foreign, &state));
        assert!(!inventory_identity_matches(id, &json!({}), &state));
        for pointer in ["/thread_id", "/checkpoint/thread_id"] {
            for value in [json!(RUN_ID), Value::Null, json!("invalid")] {
                let mut wrong = state.clone();
                *wrong.pointer_mut(pointer).unwrap() = value;
                assert!(!inventory_identity_matches(id, &current, &wrong));
            }
        }
    }

    #[test]
    fn pagination_requires_full_pages_and_rejects_overflow() {
        assert_eq!(next_offset(0, &[]).unwrap(), None);
        assert_eq!(
            next_offset(1, &vec![Value::Null; PAGE_SIZE]).unwrap(),
            Some(101)
        );
        assert!(next_offset(usize::MAX, &vec![Value::Null; PAGE_SIZE]).is_err());
        assert!(next_offset(0, &vec![Value::Null; PAGE_SIZE + 1]).is_err());
    }

    #[tokio::test]
    async fn inventory_rejects_foreign_state_and_equivalent_duplicate_ids() {
        async fn assistants() -> Json<Value> {
            Json(json!([{"assistant_id": ASSISTANT_ID, "graph_id": "decepticon"}]))
        }
        async fn schema() -> Json<Value> {
            Json(json!({"state_schema":{"properties":{"messages":{}}}}))
        }
        for duplicate in [false, true] {
            let app = Router::new()
                .route("/assistants/search", post(assistants))
                .route("/assistants/{id}/schemas", get(schema))
                .route("/threads/search", post(move || async move {
                    let row = json!({"thread_id": SESSION_ID, "status":"idle",
                                     "updated_at":"2026-12-08T00:00:00Z"});
                    let mut rows = vec![row.clone()];
                    if duplicate {
                        let mut other = row;
                        other["thread_id"] = json!(SESSION_ID.to_uppercase());
                        rows.push(other);
                    }
                    Json(json!(rows))
                }))
                .route("/threads/{id}", get(|| async {
                    Json(json!({"thread_id": SESSION_ID, "status":"idle",
                                "updated_at":"2026-12-08T00:00:00Z"}))
                }))
                .route("/threads/{id}/state", get(move || async move {
                    Json(json!({"checkpoint":{"thread_id": if duplicate { SESSION_ID } else { RUN_ID },
                                               "checkpoint_id":"c1"},
                                "next":[], "tasks":[], "interrupts":[], "values":{"messages":[]}}))
                }));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address =
                Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
            let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let error = audit(&Client::new(), &Client::new(), &address, &address)
                .await
                .err()
                .unwrap();
            server.abort();
            assert_eq!(
                error,
                if duplicate {
                    "legacy thread search changed during pagination"
                } else {
                    "legacy thread changed during audit"
                }
            );
        }
    }

    #[tokio::test]
    async fn inventory_checks_target_assistant_and_full_state_schema() {
        let original =
            json!({"properties": {"messages": {"type": "array"}, "draft": {"type": "string"}}});
        let reordered =
            json!({"properties": {"draft": {"type": "string"}, "messages": {"type": "array"}}});
        let mut changed_type = original.clone();
        changed_type["properties"]["messages"]["type"] = json!("object");
        let mut changed_requirements = original.clone();
        changed_requirements["required"] = json!(["messages"]);

        for (assistant_id, final_schema, expected_error) in [
            (ASSISTANT_ID, reordered, None),
            (
                RUN_ID,
                original.clone(),
                Some("Quantum assistant changed during audit"),
            ),
            (
                ASSISTANT_ID,
                changed_type,
                Some("Quantum assistant schema changed during audit"),
            ),
            (
                ASSISTANT_ID,
                changed_requirements,
                Some("Quantum assistant schema changed during audit"),
            ),
        ] {
            let initial_schema = original.clone();
            let calls = Arc::new(AtomicUsize::new(0));
            let searches = Arc::clone(&calls);
            let app = Router::new()
                .route(
                    "/assistants/search",
                    post(move || async move {
                        let id = if searches.fetch_add(1, Ordering::Relaxed) == 0 {
                            ASSISTANT_ID
                        } else {
                            assistant_id
                        };
                        Json(json!([{"assistant_id": id, "graph_id": "decepticon"}]))
                    }),
                )
                .route(
                    "/assistants/{id}/schemas",
                    get(move || async move {
                        let schema = if calls.load(Ordering::Relaxed) == 1 {
                            initial_schema
                        } else {
                            final_schema
                        };
                        Json(json!({"state_schema": schema}))
                    }),
                )
                .route("/threads/search", post(|| async { Json(json!([])) }));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address =
                Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
            let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let audit_error = audit(
                &audit_client().unwrap(),
                &audit_client().unwrap(),
                &address,
                &address,
            )
            .await
            .err();
            server.abort();
            assert_eq!(audit_error.as_deref(), expected_error);
        }
    }

    #[tokio::test]
    async fn pages_all_threads_without_echoing_checkpoint_values() {
        async fn assistants() -> Json<Value> {
            Json(
                json!([{"assistant_id":"12345678-0000-0000-0000-000000000000","graph_id":"decepticon"}]),
            )
        }
        async fn schema() -> Json<Value> {
            Json(json!({"state_schema":{"properties":{"messages":{}}}}))
        }
        async fn threads(Json(body): Json<Value>) -> Json<Value> {
            let offset = body["offset"].as_u64().unwrap() as u128;
            let count = if offset == 0 { 100 } else { 1 };
            Json(Value::Array(
                (offset + 1..offset + count + 1)
                    .map(|n| json!({"thread_id":Uuid::from_u128(n).to_string(),"status":"idle","updated_at":"2026-12-08T00:00:00Z"}))
                    .collect(),
            ))
        }
        async fn state(Path(_id): Path<String>) -> Json<Value> {
            Json(
                json!({"next":[],"tasks":[],"interrupts":[],"checkpoint":{"checkpoint_id":"c1"},"values":{"messages":[{"content":"secret checkpoint text"}],"search_state":{"token":"secret token"}}}),
            )
        }
        async fn thread(Path(id): Path<String>) -> Json<Value> {
            Json(json!({"thread_id":id,"status":"idle","updated_at":"2026-12-08T00:00:00Z"}))
        }
        let app = Router::new()
            .route("/assistants/search", post(assistants))
            .route("/assistants/{id}/schemas", get(schema))
            .route("/threads/search", post(threads))
            .route("/threads/{id}/state", get(state))
            .route("/threads/{id}", get(thread));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let summary = audit(&Client::new(), &Client::new(), &address, &address)
            .await
            .unwrap();
        server.abort();
        assert_eq!(summary.total, 101);
        assert_eq!(summary.completed, 101);
        assert_eq!(summary.completed_with_unsupported_state, 101);
        assert_eq!(summary.unsupported_nonempty_keys["search_state"], 101);
        let report = serde_json::to_string(&summary).unwrap();
        assert!(!report.contains("secret checkpoint text"));
        assert!(!report.contains("secret token"));
        assert!(!report.contains("00000000-0000-0000"));
    }

    #[tokio::test]
    async fn redirect_does_not_contact_an_unselected_origin() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };

        let hits = Arc::new(AtomicUsize::new(0));
        let destination_hits = Arc::clone(&hits);
        let destination = Router::new().route(
            "/threads/search",
            post(move || async move {
                destination_hits.fetch_add(1, Ordering::Relaxed);
                Json(json!([]))
            }),
        );
        let destination_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let redirect_target = format!(
            "http://{}/threads/search",
            destination_listener.local_addr().unwrap()
        );
        let destination_task = tokio::spawn(async move {
            axum::serve(destination_listener, destination)
                .await
                .unwrap()
        });

        let source = Router::new().route(
            "/threads/search",
            post(move || async move {
                (
                    AxumStatus::TEMPORARY_REDIRECT,
                    [(axum::http::header::LOCATION, redirect_target)],
                )
            }),
        );
        let source_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let source_url =
            Url::parse(&format!("http://{}", source_listener.local_addr().unwrap())).unwrap();
        let source_task =
            tokio::spawn(async move { axum::serve(source_listener, source).await.unwrap() });

        let result = get_json(
            &audit_client().unwrap(),
            Method::POST,
            &source_url,
            "/threads/search",
            Some(json!({})),
            "legacy thread search",
        )
        .await;
        source_task.abort();
        destination_task.abort();

        assert_eq!(hits.load(Ordering::Relaxed), 0);
        assert_eq!(
            result.unwrap_err(),
            "legacy thread search API returned HTTP 307 Temporary Redirect"
        );
    }

    #[tokio::test]
    async fn http_errors_do_not_disclose_response_body_or_address() {
        async fn fail() -> (AxumStatus, &'static str) {
            (AxumStatus::INTERNAL_SERVER_ERROR, "secret response body")
        }
        let app = Router::new().route("/threads/search", post(fail));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let error = get_json(
            &Client::new(),
            Method::POST,
            &address,
            "/threads/search",
            Some(json!({})),
            "legacy thread search",
        )
        .await
        .unwrap_err();
        server.abort();
        assert!(error.starts_with("legacy thread search API returned HTTP 500"));
        assert!(!error.contains("secret"));
        assert!(!error.contains(address.as_str()));
    }
}
