//! Pausing, cancelling and switching with a run in progress.

use std::rc::Rc;
use std::time::Duration;

use decepticon_tui::api::GraphApi;
use decepticon_tui::error::Error;
use futures::channel::oneshot;
use serde_json::{Value, json};

use crate::common::{Server, reply};
use crate::local;
use crate::mock::*;

/// A reply the test sends later.
fn later() -> (
    oneshot::Sender<Value>,
    decepticon_tui::api::ApiFuture<Value>,
) {
    let (sender, receiver) = oneshot::channel();
    (
        sender,
        Box::pin(async move { receiver.await.map_err(|_| Error::new("dropped")) }),
    )
}

/// Start switching without waiting for the result.
fn start_switch(fixture: &Fixture, assistant: &'static str) -> tokio::task::JoinHandle<bool> {
    let agent = fixture.agent.clone();
    tokio::task::spawn_local(async move { agent.select_assistant(assistant, None).await })
}

#[tokio::test(start_paused = true)]
async fn waits_for_server_interruption_and_restores_the_paused_mode_and_queue() {
    local(async {
        let fixture = Fixture::new();
        let stream = fixture.api.control();
        let (acknowledge, cancelled) = later();
        fixture.api.cancel_replies.borrow_mut().push_back(cancelled);
        fixture.submit("plan").await;
        emit(&stream, metadata("plan-run")).await;
        fixture.agent.enqueue("queued plan");
        let switching = start_switch(&fixture, "autobot");
        flush().await;
        assert_eq!(fixture.assistant(), "soundwave");
        acknowledge.send(Value::Null).expect("waiting");
        assert!(switching.await.expect("switch"));
        assert_eq!(fixture.assistant(), "autobot");
        {
            let cancels = fixture.api.cancels.borrow();
            assert_eq!(cancels.len(), 1);
            assert_eq!(
                (cancels[0].thread.as_str(), cancels[0].run.as_str()),
                ("thread-1", "plan-run")
            );
            assert_eq!(
                (cancels[0].wait, cancels[0].action.as_str()),
                (true, "interrupt")
            );
        }
        // The aborted reader may already have dropped the stream.
        drop(stream.unbounded_send(Ok(values(
            json!([{ "type": "ai", "content": "late plan" }]),
        ))));
        flush().await;
        assert!(!fixture.has("late plan"));
        fixture.select("soundwave").await;
        assert_eq!(
            (fixture.state(), fixture.queued()),
            ("paused", vec!["queued plan".into()])
        );
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn keeps_the_active_mode_and_never_commits_when_server_interruption_fails() {
    for next in ["autobot", "soundwave"] {
        local(async {
            let fixture = Fixture::new();
            let stream = fixture.api.control();
            fixture
                .api
                .cancel_replies
                .borrow_mut()
                .push_back(ready(Err(Error::new("pause unavailable"))));
            fixture.submit("plan").await;
            emit(&stream, metadata("plan-run")).await;
            let commit = Box::new(|| -> futures::future::LocalBoxFuture<'static, _> {
                panic!("commit must not run")
            });
            assert!(!fixture.agent.select_assistant(next, Some(commit)).await);
            assert!(fixture.error().contains("pause unavailable"));
            assert_eq!(
                (fixture.assistant().as_str(), fixture.state()),
                ("soundwave", "streaming")
            );
        })
        .await;
    }
}

#[tokio::test(start_paused = true)]
async fn keeps_the_original_paused_session_recoverable_when_a_mode_lookup_fails() {
    local(async {
        let fixture = Fixture::with(&[], true, |_, _| {});
        let stream = fixture.api.control();
        settle().await;
        fixture.submit("original").await;
        emit(&stream, metadata("active-run")).await;
        fixture
            .api
            .searches
            .borrow_mut()
            .push_back(Err(Error::new("lookup offline")));
        assert!(!fixture.select("decepticon").await);
        assert_eq!(
            (fixture.assistant().as_str(), fixture.state()),
            ("soundwave", "paused")
        );
        fixture.agent.resume(None, false);
        settle().await;
        assert_eq!(fixture.api.run_count(), 2);
        assert_eq!(fixture.api.runs.borrow()[1].command()["resume"], true);
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn isolates_a_late_thread_creation_after_switching_while_connecting() {
    local(async {
        let fixture = Fixture::new();
        let (finish, created) = later();
        fixture.api.creates.borrow_mut().push_back(created);
        fixture.agent.submit("plan");
        flush().await;
        fixture.select("decepticon").await;
        finish
            .send(json!({ "thread_id": "old-thread" }))
            .expect("waiting");
        settle().await;
        fixture.submit("red").await;
        assert_eq!(fixture.api.created.borrow().len(), 2);
        assert_ne!(fixture.api.runs.borrow()[0].thread, "old-thread");
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn waits_for_metadata_before_interrupting_and_rejects_a_competing_switch() {
    local(async {
        let fixture = Fixture::new();
        let stream = fixture.api.control();
        fixture.submit("plan").await;
        let switching = start_switch(&fixture, "autobot");
        flush().await;
        assert!(!fixture.select("decepticon").await);
        assert!(fixture.api.cancels.borrow().is_empty());
        emit(&stream, metadata("late-run")).await;
        assert!(switching.await.expect("switch"));
        assert_eq!(fixture.api.cancels.borrow()[0].run, "late-run");
        assert_eq!(fixture.assistant(), "autobot");
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn shares_one_ten_second_deadline_between_metadata_and_server_cancellation() {
    local(async {
        let fixture = Fixture::new();
        let stream = fixture.api.control();
        fixture
            .api
            .cancel_replies
            .borrow_mut()
            .push_back(Box::pin(std::future::pending()));
        fixture.agent.submit("plan");
        flush().await;
        let switching = start_switch(&fixture, "autobot");
        flush().await;
        tokio::time::sleep(Duration::from_millis(6000)).await;
        emit(&stream, metadata("delayed-run")).await;
        let signal = fixture.api.cancels.borrow()[0].signal.clone();
        assert!(!signal.is_aborted());
        tokio::time::sleep(Duration::from_millis(3990)).await;
        assert!(!switching.is_finished());
        tokio::time::sleep(Duration::from_millis(15)).await;
        assert!(switching.is_finished());
        assert!(!switching.await.expect("switch"));
        assert!(signal.is_aborted());
        assert_eq!(
            (fixture.assistant().as_str(), fixture.state()),
            ("soundwave", "streaming")
        );
        assert!(
            fixture
                .error()
                .contains("Server pause did not acknowledge within 10 seconds.")
        );
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn restores_a_pending_question_after_visiting_another_mode() {
    local(async {
        let fixture = Fixture::new();
        fixture.api.play(vec![
            metadata("question-run"),
            custom(json!({ "type": "ask_user_question", "question": "Scope?", "tool_call_id": "scope-question" })),
        ]);
        fixture.submit("plan").await;
        let question = fixture.agent.view().active_question.clone();
        assert!(question.is_some());
        fixture.select("autobot").await;
        assert_eq!(fixture.agent.view().active_question, None);
        fixture.select("soundwave").await;
        assert_eq!(fixture.agent.view().active_question, question);
        assert_eq!(fixture.state(), "paused");
        assert!(fixture.api.cancels.borrow().is_empty());
    })
    .await;
}

/// Runs on the real clock for ten seconds: the client's own retries must not
/// outlive the control deadline.
#[tokio::test]
async fn bounds_retry_backoff_when_the_cancellation_endpoint_keeps_failing() {
    local(async {
        let server = Server::start(|_| reply(503, "text/plain", "pause unavailable".into())).await;
        let fixture = Fixture::new();
        let client = Rc::new(fixture.host.client(&server.url));
        let stream = fixture.api.control();
        fixture.agent.submit("plan");
        flush().await;
        emit(&stream, metadata("retry-run")).await;
        // The scripted reply forwards to the real client.
        let request = client.cancel_run(
            "thread-1",
            "retry-run",
            true,
            "interrupt",
            Default::default(),
        );
        fixture.api.cancel_replies.borrow_mut().push_back(request);
        let switched =
            tokio::time::timeout(Duration::from_secs(11), fixture.select("autobot")).await;
        assert!(!server.requests().is_empty());
        assert_eq!(switched, Ok(false));
        assert!(fixture.api.cancels.borrow()[0].signal.is_aborted());
        assert_eq!(
            (fixture.assistant().as_str(), fixture.state()),
            ("soundwave", "streaming")
        );
        assert!(!fixture.error().is_empty());
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn rechecks_scope_and_preserves_the_red_question_when_approval_became_stale() {
    for method in ["resume", "answer"] {
        local(async {
            let fixture = Fixture::new();
            fixture.api.play(vec![
                metadata("red-question-run"),
                question("red-question", "Continue?"),
            ]);
            fixture.select("decepticon").await;
            fixture.submit("approved Red").await;
            let question = fixture.agent.view().active_question.clone();
            fixture.select("soundwave").await;
            fixture
                .checks
                .red
                .borrow_mut()
                .push_back(Error::new("Red scope changed"));
            fixture.select("decepticon").await;
            fixture.reply(method, "yes").await;
            assert_eq!(fixture.api.run_count(), 1);
            assert!(fixture.error().contains("Red scope changed"));
            assert!(question.is_some() && fixture.agent.view().active_question == question);
            assert_eq!(fixture.state(), "paused");
        })
        .await;
    }
}

#[tokio::test(start_paused = true)]
async fn preserves_the_blue_question_when_the_sensor_disconnects() {
    for method in ["resume", "answer"] {
        local(async {
            let fixture = Fixture::new();
            fixture.checks.blue.borrow_mut().extend([true, false]);
            fixture.api.play(vec![
                metadata("blue-question-run"),
                question("blue-question", "Inspect?"),
            ]);
            fixture.select("autobot").await;
            fixture.submit("inspect telemetry").await;
            let question = fixture.agent.view().active_question.clone();
            fixture.reply(method, "yes").await;
            assert_eq!(fixture.api.run_count(), 1);
            assert!(fixture.error().contains("Blue sensor is unavailable"));
            assert!(question.is_some() && fixture.agent.view().active_question == question);
            assert_eq!(fixture.state(), "paused");
        })
        .await;
    }
}

#[tokio::test(start_paused = true)]
async fn switches_during_resume_preparation_without_cancelling_the_old_paused_run() {
    local(async {
        let fixture = Fixture::new();
        fixture.api.play(vec![
            metadata("paused-run"),
            question("paused-question", "Continue?"),
        ]);
        fixture.submit("plan").await;
        let (finish, state) = later();
        fixture.api.states.borrow_mut().push_back(state);
        fixture.agent.resume(Some("yes"), false);
        flush().await;
        fixture.select("autobot").await;
        assert!(fixture.api.cancels.borrow().is_empty());
        finish.send(json!({ "values": {} })).expect("waiting");
        settle().await;
        assert_eq!(
            (fixture.assistant().as_str(), fixture.api.run_count()),
            ("autobot", 1)
        );
        fixture.select("soundwave").await;
        assert_eq!(
            (fixture.state(), fixture.question_id().as_deref()),
            ("paused", Some("paused-question"))
        );
    })
    .await;
}
