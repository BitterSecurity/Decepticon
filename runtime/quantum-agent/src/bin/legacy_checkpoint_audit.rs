//! Read-only inventory of legacy LangGraph checkpoints before a Rust cutover.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::env;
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

async fn target_keys(client: &Client, base: &Url) -> Result<BTreeSet<String>, String> {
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
    Uuid::parse_str(id).map_err(|_| "Quantum assistant has an invalid ID")?;
    let schema = get_json(
        client,
        Method::GET,
        base,
        &format!("/assistants/{id}/schemas"),
        None,
        "Quantum assistant schema",
    )
    .await?;
    let properties = schema
        .pointer("/state_schema/properties")
        .and_then(Value::as_object)
        .ok_or("Quantum assistant has no state schema properties")?;
    Ok(properties.keys().cloned().collect())
}

async fn audit(client: &Client, legacy: &Url, target: &Url) -> Result<AuditSummary, String> {
    let supported_keys = target_keys(client, target).await?;
    let mut seen = HashSet::new();
    let mut summary = AuditSummary::default();
    let mut offset = 0;
    loop {
        let page = get_json(
            client,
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
            Uuid::parse_str(id).map_err(|_| "legacy thread has an invalid ID")?;
            let updated_at = thread
                .get("updated_at")
                .and_then(Value::as_str)
                .ok_or("legacy thread has no update timestamp")?;
            if !seen.insert(id.to_owned()) {
                return Err("legacy thread search changed during pagination".into());
            }
            let state = get_json(
                client,
                Method::GET,
                legacy,
                &format!("/threads/{id}/state"),
                None,
                "legacy thread state",
            )
            .await?;
            let current = get_json(
                client,
                Method::GET,
                legacy,
                &format!("/threads/{id}"),
                None,
                "legacy thread recheck",
            )
            .await?;
            if current.get("status") != thread.get("status")
                || current.get("updated_at").and_then(Value::as_str) != Some(updated_at)
            {
                return Err("legacy thread changed during audit".into());
            }
            summary.observe(classify(thread, &state), &state, &supported_keys);
        }
        match next_offset(offset, page)? {
            Some(next) => offset = next,
            None => {
                if target_keys(client, target).await? != supported_keys {
                    return Err("Quantum assistant schema changed during audit".into());
                }
                return Ok(summary);
            }
        }
    }
}

fn audit_client() -> Result<Client, reqwest::Error> {
    Client::builder()
        .timeout(Duration::from_secs(20))
        // Only the two explicitly selected endpoints are authorized for this audit.
        .redirect(reqwest::redirect::Policy::none())
        .build()
}

#[tokio::main]
async fn main() -> ExitCode {
    let mut args = env::args().skip(1);
    let (Some(legacy), Some(target), None) = (args.next(), args.next(), args.next()) else {
        eprintln!("usage: legacy_checkpoint_audit <legacy-api-url> <quantum-api-url>");
        return ExitCode::FAILURE;
    };
    let (Ok(legacy), Ok(target)) = (Url::parse(&legacy), Url::parse(&target)) else {
        eprintln!("both API addresses must be absolute URLs");
        return ExitCode::FAILURE;
    };
    if !matches!(legacy.scheme(), "http" | "https") || !matches!(target.scheme(), "http" | "https")
    {
        eprintln!("both API addresses must use HTTP or HTTPS");
        return ExitCode::FAILURE;
    }
    let client = match audit_client() {
        Ok(client) => client,
        Err(_) => {
            eprintln!("cannot initialize HTTP client");
            return ExitCode::FAILURE;
        }
    };
    match audit(&client, &legacy, &target).await {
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
        http::StatusCode as AxumStatus,
        routing::{get, post},
    };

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
        let summary = audit(&Client::new(), &address, &address).await.unwrap();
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
