//! Session scoping against a loopback LangGraph API.

mod common;

use std::rc::Rc;
use std::sync::{Arc, Mutex};

use common::{Seen, Server, reply_json};
use decepticon_tui::env::Env;
use decepticon_tui::error::Error;
use decepticon_tui::host::Host;
use decepticon_tui::signal::AbortSignal;
use decepticon_tui::utils::thread_store::*;
use serde_json::{Value, json};

fn host(server: &Server, extra: &[(&str, &str)]) -> Rc<Host> {
    let base = [("DECEPTICON_API_URL", server.url.as_str())];
    Host::new(Env::from_pairs(base.iter().chain(extra).copied())).expect("host")
}

async fn validate(host: &Host, id: &str) -> Result<ThreadEntry, Error> {
    validate_thread(host, id, AbortSignal::default()).await
}

fn refused<T: std::fmt::Debug>(result: Result<T, Error>, text: &str) {
    let error = result.expect_err("refusal");
    assert_eq!(error.name, "SessionScopeError");
    assert!(error.message.contains(text), "{}", error.message);
}

#[tokio::test]
async fn reports_session_list_authentication_failure_instead_of_an_empty_history() {
    let server =
        Server::start(|_| reply_json(401, &json!({ "detail": "Session access denied" }))).await;
    let error = list_threads(&host(&server, &[]), ThreadListOptions::default())
        .await
        .expect_err("401");
    assert!(
        error.message.contains("Session access denied"),
        "{}",
        error.message
    );
}

fn paged(request: &Seen) -> Value {
    if request.url != "/threads/search" {
        let legacy = request.url == "/threads/legacy";
        let metadata = if legacy {
            json!({})
        } else {
            json!({ "engagement_name": "B", "assistantId": "soundwave" })
        };
        return json!({ "thread_id": "foreign", "updated_at": "2026-10-17", "metadata": metadata });
    }
    let offset = request.json()["offset"].as_u64().expect("offset");
    let count = if offset == 0 { 100 } else { 5 };
    let thread = |index| {
        json!({ "thread_id": format!("t-{}", offset + index), "updated_at": "2026-10-17",
            "metadata": { "engagement_name": "A", "assistantId": "soundwave" } })
    };
    (0..count).map(thread).collect()
}

#[tokio::test]
async fn retrieves_scoped_history_beyond_twenty_and_refuses_foreign_or_legacy_resumes() {
    let server = Server::start(|request| reply_json(200, &paged(request))).await;
    let host = host(&server, &[("DECEPTICON_ENGAGEMENT", "A")]);
    let entries = list_threads(&host, ThreadListOptions::default())
        .await
        .expect("threads");
    assert_eq!(entries.len(), 105);
    let requests: Vec<Value> = server.requests().iter().map(Seen::json).collect();
    assert_eq!(
        requests
            .iter()
            .map(|request| request["offset"].clone())
            .collect::<Vec<_>>(),
        [0, 100]
    );
    assert!(
        requests
            .iter()
            .all(|request| request["metadata"] == json!({ "engagement_name": "A" }))
    );
    refused(validate(&host, "foreign").await, "different engagement");
    refused(validate(&host, "legacy").await, "Legacy session");
}

/// Merge a metadata update into the stored thread.
fn merge(metadata: &mut Value, request: &Seen) {
    let update = request.json()["metadata"]
        .as_object()
        .cloned()
        .expect("metadata");
    metadata.as_object_mut().expect("object").extend(update);
}

#[tokio::test]
async fn adopts_a_legacy_session_only_after_confirmation_and_refuses_foreign_checkpoint_state() {
    let initial = json!({ "decepticon_assistant": "soundwave", "title": "old history" });
    let state = Arc::new(Mutex::new((initial, "A")));
    let shared = state.clone();
    let server = Server::start(move |request| {
        let mut state = shared.lock().expect("state");
        if request.url.ends_with("/state") {
            let values = json!({ "engagement_name": state.1, "workspace_path": "/workspace" });
            return reply_json(200, &json!({ "values": values }));
        }
        if request.method == "PATCH" {
            merge(&mut state.0, request);
        }
        reply_json(
            200,
            &json!({ "thread_id": "legacy", "updated_at": "2026-10-17", "metadata": state.0 }),
        )
    })
    .await;
    let host = host(
        &server,
        &[
            ("DECEPTICON_ENGAGEMENT", "A"),
            ("DECEPTICON_WORKSPACE_PATH", "/workspace"),
        ],
    );
    let updates = || {
        server
            .requests()
            .iter()
            .filter(|request| request.method == "PATCH")
            .count()
    };
    let adopted = claim_legacy_thread(&host, "legacy").await.expect("adopted");
    assert_eq!(adopted.engagement_name.as_deref(), Some("A"));
    assert_eq!(adopted.assistant_id, "soundwave");
    assert_eq!(updates(), 1);
    *state.lock().expect("state") = (json!({ "assistantId": "soundwave" }), "B");
    refused(
        claim_legacy_thread(&host, "legacy").await,
        "different engagement",
    );
    assert_eq!(updates(), 1);
}

#[tokio::test]
async fn resumes_only_sessions_bound_to_the_current_engagement_and_runtime_workspace() {
    let server = Server::start(|request| {
        let path = match () {
            () if request.url.contains("nested") => "/workspace/owned-case",
            () if request.url.contains("foreign") => "/workspace/sibling",
            () => "/workspace",
        };
        let scope = json!({ "engagement_name": "owned-case", "assistantId": "decepticon", "workspace_path": path });
        reply_json(200, &if request.url.ends_with("/state") {
            json!({ "values": scope })
        } else {
            json!({ "thread_id": "session", "updated_at": "2026-10-25", "metadata": scope })
        })
    })
    .await;
    let host = host(
        &server,
        &[
            ("DECEPTICON_ENGAGEMENT", "owned-case"),
            ("DECEPTICON_WORKSPACE_PATH", "/host-view/owned-case"),
            ("DECEPTICON_RUNTIME_WORKSPACE_PATH", "/workspace"),
        ],
    );
    let saved = validate(&host, "canonical").await.expect("thread");
    assert_eq!(saved.workspace_path.as_deref(), Some("/workspace"));
    assert!(
        read_thread_snapshot(&host, "canonical")
            .await
            .expect("state")
            .is_object()
    );
    refused(
        validate(&host, "nested").await,
        "different engagement or workspace",
    );
    refused(
        validate(&host, "foreign").await,
        "different engagement or workspace",
    );
    save_thread(
        &host,
        "canonical",
        "decepticon",
        "new",
        &host.runtime_workspace(),
    )
    .await
    .expect("save");
    let writes: Vec<_> = server
        .requests()
        .into_iter()
        .filter(|request| request.method == "PATCH")
        .collect();
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].json()["metadata"]["workspace_path"], "/workspace");
    host.env.set("DECEPTICON_ENGAGEMENT", "sibling");
    refused(
        validate(&host, "canonical").await,
        "different engagement or workspace",
    );
}

#[tokio::test]
async fn reopens_a_saved_current_intake_thread_after_restart_without_adopting_legacy_intake() {
    let metadata = Mutex::new(
        json!({ "engagement_name": "owned", "workspace_path": "/workspace",
        "assistantId": "decepticon_intake", "title": "Scope interview" }),
    );
    let server = Server::start(move |request| {
        let mut metadata = metadata.lock().expect("metadata");
        if request.method == "PATCH" {
            merge(&mut metadata, request);
        }
        let legacy = request.url.contains("legacy-intake");
        let shown = if legacy {
            json!({ "decepticon_assistant": "decepticon_intake" })
        } else {
            metadata.clone()
        };
        let id = if legacy {
            "legacy-intake"
        } else {
            "current-intake"
        };
        reply_json(
            200,
            &json!({ "thread_id": id, "updated_at": "2026-12-16T00:00:00Z", "metadata": shown }),
        )
    })
    .await;
    let scope = [
        ("DECEPTICON_ENGAGEMENT", "owned"),
        ("DECEPTICON_RUNTIME_WORKSPACE_PATH", "/workspace"),
    ];
    let initial = host(&server, &scope);
    save_thread(
        &initial,
        "current-intake",
        "decepticon_intake",
        "Scope interview",
        "/workspace",
    )
    .await
    .expect("save");
    let restarted = host(&server, &scope);
    let saved = validate(&restarted, "current-intake")
        .await
        .expect("thread");
    assert_eq!(saved.assistant_id, "decepticon_intake");
    assert_eq!(saved.engagement_name.as_deref(), Some("owned"));
    assert_eq!(saved.workspace_path.as_deref(), Some("/workspace"));
    refused(
        claim_legacy_thread(&restarted, "legacy-intake").await,
        "no supported assistant",
    );
}
