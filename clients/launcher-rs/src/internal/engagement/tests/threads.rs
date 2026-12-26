use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::super::transcript::TranscriptMessage;
use super::super::{cancel_run, find_active_run, replay_limit, resolve_thread_id};
use crate::internal::platform::go::Context;
use crate::internal::platform::http::HttpClient;
use crate::internal::platform::testserver::{reply, serve};

const THREAD: &str = "01a16679-e6af-4d09-a238-57ae6af4e79c";

/// The thread's state carries the wrong name on purpose: a plan document that
/// engagements shared overwrote it.
fn lang_graph(runs: &'static str, cancel_status: u16) -> (String, Arc<AtomicBool>) {
    let cancelled = Arc::new(AtomicBool::new(false));
    let seen = Arc::clone(&cancelled);
    let base = serve(move |request| {
        let line = request.line.replace(THREAD, "ID");
        match line.trim_end_matches(" HTTP/1.1") {
            "POST /threads/search" => reply(200, format!(r#"[{{"thread_id": "{THREAD}"}}]"#)),
            "GET /threads/ID/state" => reply(
                200,
                r#"{"values": {"engagement_name": "release-verify-1059", "messages": []}}"#,
            ),
            line if line.starts_with("GET /threads/ID/runs?") => reply(200, runs),
            "POST /threads/ID/runs/run-active/cancel" => {
                seen.store(true, Ordering::SeqCst);
                reply(cancel_status, "")
            }
            _ => reply(404, "404 page not found\n"),
        }
    });
    (base, cancelled)
}

fn client() -> (Context, HttpClient) {
    (Context::background(), HttpClient::default())
}

#[test]
fn the_newest_cancellable_run_is_active() {
    let (base, _) = lang_graph(
        r#"[
            {"run_id": "run-done", "status": "success", "assistant_id": "a1"},
            {"run_id": "run-active", "status": "running", "assistant_id": "a2"},
            {"run_id": "run-pending", "status": "pending", "assistant_id": "a3"}
        ]"#,
        204,
    );
    let (ctx, client) = client();
    let run = find_active_run(&ctx, &client, &base, THREAD)
        .unwrap()
        .unwrap();
    assert_eq!((&*run.run_id, &*run.status), ("run-active", "running"));
}

#[test]
fn finished_runs_are_not_active() {
    let runs = r#"[{"run_id": "run-done", "status": "error", "assistant_id": "a1"}]"#;
    let (base, _) = lang_graph(runs, 204);
    let (ctx, client) = client();
    assert_eq!(find_active_run(&ctx, &client, &base, THREAD), Ok(None));
}

#[test]
fn cancelling_reports_a_refusal() {
    let (ctx, client) = client();
    let (base, cancelled) = lang_graph("null", 204);
    cancel_run(&ctx, &client, &base, THREAD, "run-active").unwrap();
    assert!(cancelled.load(Ordering::SeqCst));
    let (base, _) = lang_graph("null", 403);
    let error = cancel_run(&ctx, &client, &base, THREAD, "run-active").unwrap_err();
    assert!(error.to_string().contains("403"), "{error}");
}

#[test]
fn a_run_input_decides_the_name_of_a_thread() {
    let runs =
        r#"[{"run_id": "run-active", "kwargs": {"input": {"engagement_name": "cancel-verify"}}}]"#;
    let (base, _) = lang_graph(runs, 204);
    let (ctx, client) = client();
    for name in ["cancel-verify", " Cancel-VERIFY ", THREAD] {
        let resolved = resolve_thread_id(&ctx, &client, &base, name);
        assert_eq!(resolved.as_deref(), Ok(THREAD), "{name}");
    }
    let error = resolve_thread_id(&ctx, &client, &base, "release-verify-1059").unwrap_err();
    assert_eq!(
        error.to_string(),
        r#"no thread found for engagement "release-verify-1059""#
    );
    // As long as a thread id, but with a hyphen too many: this is a name.
    let name = "01a16679-e6af-4d09-a238-57ae6af4-79c";
    let error = resolve_thread_id(&ctx, &client, &base, name).unwrap_err();
    assert!(error.to_string().starts_with("no thread found"), "{error}");
    // Without a name in the run's input, the state's name counts.
    let (base, _) = lang_graph("[]", 204);
    let resolved = resolve_thread_id(&ctx, &client, &base, "release-verify-1059");
    assert_eq!(resolved.as_deref(), Ok(THREAD));
}

#[test]
fn a_replay_ends_with_the_latest_messages() {
    let message = |role: &str, content: &str| TranscriptMessage {
        role: role.to_owned(),
        content: content.to_owned(),
    };
    let all = [
        message("human", "a"),
        message("ai", " \n"),
        message("tool", ""),
        message("ai", "b"),
    ];
    let shown = [all[0].clone(), all[2].clone(), all[3].clone()];
    for limit in [-1, 0, 3, 9] {
        assert_eq!(replay_limit(&all, limit), shown);
    }
    assert_eq!(replay_limit(&all, 2), shown[1..]);
}
