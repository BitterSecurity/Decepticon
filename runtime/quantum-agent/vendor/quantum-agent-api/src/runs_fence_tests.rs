//! A run's attempts after a database outage (prod soak lgfix3, Postgres restarted at t=1250 s):
//! the instance executing an attempt cannot renew its lease while Postgres is down, so once it
//! is back another instance takes the run over (the next attempt). The first attempt, still
//! retrying its writes, must then leave the run to the new one — one recorded result, one
//! webhook — and a client waiting on the first instance must get the run's output, not `null`.

use super::*;
use axum::body::Body;
use axum::http::Request;
use http_body_util::BodyExt;
use tower::ServiceExt;

async fn call(r: &axum::Router, method: &str, uri: &str, body: Value) -> (axum::http::StatusCode, Value) {
    let req = Request::builder().method(method).uri(uri).header("content-type", "application/json").body(Body::from(body.to_string())).unwrap();
    let res = r.clone().oneshot(req).await.unwrap();
    let s = res.status();
    let b = res.into_body().collect().await.unwrap().to_bytes();
    (s, if b.is_empty() { Value::Null } else { serde_json::from_slice(&b).unwrap() })
}

/// An in-memory server with one finished run: (app, router, thread id, the run as stored).
async fn finished_run() -> (App, axum::Router, String, Run) {
    let mut graphs = crate::GraphRegistry::new();
    graphs.register_factory("chain", crate::testing::counter(&["n0", "n1"], 0)).unwrap();
    let app = crate::AppState::new(crate::ServerConfig::in_memory(graphs)).await;
    let r = crate::api::router(app.clone(), None);
    let tid = call(&r, "POST", "/threads", json!({})).await.1["thread_id"].as_str().unwrap().to_string();
    let out = call(&r, "POST", &format!("/threads/{tid}/runs/wait"), json!({"assistant_id": "chain", "input": {"count": 0}})).await.1;
    assert_eq!(out, json!({"count": 2}));
    let rid = call(&r, "GET", &format!("/threads/{tid}/runs"), json!({})).await.1[0]["run_id"].as_str().unwrap().to_string();
    let run = app.meta.run_get(&rid).await.unwrap().unwrap();
    (app, r, tid, run)
}

/// The run as another instance holds it after taking it over: running, the next attempt.
async fn taken_over(app: &App, run: &Run) -> Run {
    app.meta
        .run_modify(&run.run_id, &mut |r: &mut Run| {
            r.status = RunStatus::Running;
            r.attempt = run.attempt + 1;
        })
        .await
        .unwrap()
        .unwrap()
}

/// This instance's view of its attempt (1), still running.
fn first_attempt(run: &Run) -> Run {
    let mut r = run.clone();
    r.status = RunStatus::Running;
    r.attempt = 1;
    r
}

/// An attempt that failed on the outage and is requeued after the database came back does
/// not requeue a run another instance has taken over meanwhile (it would run it twice).
#[tokio::test]
async fn requeue_leaves_a_run_taken_over_by_another_attempt() {
    let (app, _r, _tid, run) = finished_run().await;
    let mine = first_attempt(&run);
    taken_over(&app, &run).await;
    let requeued = requeue(&app, &mine).await;
    let stored = app.meta.run_get(&run.run_id).await.unwrap().unwrap();
    assert!(requeued.is_none(), "requeued a run taken over by attempt 2: {:?}", requeued.map(|r| (r.status, r.attempt)));
    assert_eq!((stored.status, stored.attempt), (RunStatus::Running, 2));
}

/// The attempt that outlived its lease records nothing once the run is another attempt's: the
/// run's status and the thread stay that attempt's (before: the stale attempt overwrote the
/// status and then called a second webhook — the soak's duplicate delivery).
#[tokio::test]
async fn a_superseded_attempt_records_nothing() {
    let (app, _r, tid, run) = finished_run().await;
    let mine = first_attempt(&run);
    taken_over(&app, &run).await;
    let (t, error) = (now(), Some(json!({"error": "StaleAttempt", "message": "attempt 1"})));
    let d = Recorded { cancel: &None, status: RunStatus::Error, t: &t, graph_id: &None, snapshot: None, values: &None, error: &error, webhook: None };
    let _ = record_result(&app, &mine, &d).await.unwrap();
    let stored = app.meta.run_get(&run.run_id).await.unwrap().unwrap();
    assert_eq!((stored.status, stored.attempt), (RunStatus::Running, 2), "the stale attempt recorded its result");
    let th = app.meta.thread_get(&tid).await.unwrap().unwrap();
    assert!(th.error.is_none(), "the stale attempt wrote the thread: {:?}", th.error);
}

/// The attempt still owning the run records as before.
#[tokio::test]
async fn the_current_attempt_records_its_result() {
    let (app, _r, _tid, run) = finished_run().await;
    app.meta.run_modify(&run.run_id, &mut |r: &mut Run| r.status = RunStatus::Running).await.unwrap();
    let t = now();
    let d = Recorded { cancel: &None, status: RunStatus::Success, t: &t, graph_id: &None, snapshot: None, values: &None, error: &None, webhook: None };
    let _ = record_result(&app, &first_attempt(&run), &d).await.unwrap();
    assert_eq!(app.meta.run_get(&run.run_id).await.unwrap().unwrap().status, RunStatus::Success);
}

/// Taking over an expired run whose owner recorded its result between the take and the
/// retry does not put the finished run back in the queue.
#[tokio::test]
async fn a_takeover_does_not_retry_a_run_finished_meanwhile() {
    let (app, _r, _tid, run) = finished_run().await;
    // the take saw it running (attempt 1); the owner has recorded `success` since
    let taken = first_attempt(&run);
    assert_eq!(run.status, RunStatus::Success);
    let r = retry_orphan(&app, &taken).await.unwrap();
    let stored = app.meta.run_get(&run.run_id).await.unwrap().unwrap();
    assert_eq!((stored.status, stored.attempt), (RunStatus::Success, 1), "a finished run was requeued");
    assert!(r.is_none());
}

/// A client waiting on an attempt that was handed off (`release`: requeue found the run taken
/// over, or recording found it superseded) gets the run's output, not `null` — the soak's
/// `runs.wait`/`join` answering 200 `null` for runs that succeeded on another instance.
#[tokio::test]
async fn waiters_on_a_released_attempt_follow_the_run() {
    let (app, r, tid, run) = finished_run().await;
    let h = app.runs.new_handle(&run.run_id, &tid, false);
    let h2 = h.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        h2.release();
    });
    let (s, out) = call(&r, "GET", &format!("/threads/{tid}/runs/{}/join", run.run_id), json!({})).await;
    assert_eq!(s, axum::http::StatusCode::OK);
    assert_eq!(out, json!({"count": 2}), "the join of a released attempt answered {out}");
}

/// A run drained at shutdown on a server without a shared log continues only in its next
/// process: a client waiting on it is not answered a result the run did not produce (`null`,
/// or the thread's state before the run) — 503, and it joins the run once the server is back.
#[tokio::test]
async fn a_stopping_server_without_a_shared_log_answers_no_result_for_a_drained_run() {
    let (app, r, tid, run) = finished_run().await;
    app.meta.run_modify(&run.run_id, &mut |r: &mut Run| r.status = RunStatus::Pending).await.unwrap();
    let h = app.runs.new_handle(&run.run_id, &tid, false);
    app.stop.send_replace(true);
    let h2 = h.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        h2.release();
    });
    let (s, out) = call(&r, "GET", &format!("/threads/{tid}/runs/{}/join", run.run_id), json!({})).await;
    assert_eq!(s, axum::http::StatusCode::SERVICE_UNAVAILABLE, "answered {s} {out}");
}

/// No connection within the pool's wait is upstream's `PoolTimeout`, one of
/// `OVERLOADED_EXCEPTIONS`: 503 (a lost connection stays 500, as upstream's).
#[cfg(feature = "postgres")]
#[test]
fn a_pool_timeout_answers_503() {
    let e: crate::meta::DbError = deadpool_postgres::PoolError::Timeout(deadpool_postgres::TimeoutType::Wait).into();
    let api: crate::error::ApiError = e.into();
    assert_eq!(api.status, axum::http::StatusCode::SERVICE_UNAVAILABLE);
    let lost: crate::meta::DbError = crate::meta::DbError::new("postgres: connection closed", true);
    assert_eq!(crate::error::ApiError::from(lost).status, axum::http::StatusCode::INTERNAL_SERVER_ERROR);
}
