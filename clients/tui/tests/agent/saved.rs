//! Saved Blue sessions: a failed restore blocks input until resolved.

use decepticon_tui::commands::role_purpose::RolePurpose;
use decepticon_tui::error::{Error, Result};
use serde_json::{Value, json};

use crate::local;
use crate::mock::*;

fn blue() -> Value {
    saved("saved-blue", "autobot", "/tmp/ws")
}

fn catalog() -> Value {
    json!([{ "graph_id": "autobot" }])
}

fn checkpoint(thread: &str) -> Value {
    json!({
        "values": { "messages": [{ "type": "human", "content": format!("Transcript for {thread}") }] },
        "tasks": [{ "interrupts": [{ "value": { "type": "ask_user_question", "id": "pending", "question": "Continue?" } }] }],
    })
}

fn fixture(
    env: &[(&str, &str)],
    resume: bool,
    prepare: impl FnOnce(&MockApi, &MockChecks),
) -> Fixture {
    let env: Vec<_> = [("DECEPTICON_ASSISTANT_ID", "decepticon")]
        .iter()
        .chain(env)
        .copied()
        .collect();
    Fixture::with(&env, resume, |api, checks| {
        *api.default_state.borrow_mut() = Some(checkpoint);
        checks.blue_default.set(true);
        prepare(api, checks);
    })
}

fn users(fixture: &Fixture) -> usize {
    fixture
        .agent
        .view()
        .events
        .iter()
        .filter(|event| event.kind.as_str() == "user")
        .count()
}

async fn retry(fixture: &Fixture) {
    fixture.checks.catalog.borrow_mut().push_back(Ok(catalog()));
    fixture.api.threads.borrow_mut().push_back(Ok(blue()));
    fixture.agent.resume(Some("saved-blue"), true);
    settle().await;
    assert_eq!(
        (fixture.assistant(), fixture.thread()),
        ("autobot".into(), Some("saved-blue".into()))
    );
    assert_eq!(
        (fixture.agent.view().restoring, fixture.error()),
        (false, String::new())
    );
    assert_eq!(fixture.question_id().as_deref(), Some("pending"));
    assert!(fixture.has("Transcript for saved-blue"));
    assert_eq!(*fixture.api.state_reads.borrow(), ["saved-blue"]);
    assert_eq!(*fixture.api.touched.borrow(), ["saved-blue"]);
    assert_eq!(*fixture.checks.lookups.borrow(), ["autobot", "autobot"]);
}

#[tokio::test(start_paused = true)]
async fn blocks_submit_after_a_failed_restore_and_lets_the_user_retry_the_same_session() {
    for resume in [false, true] {
        local(async {
            let env: &[_] = if resume {
                &[]
            } else {
                &[("DECEPTICON_THREAD_ID", "saved-blue")]
            };
            let fixture = fixture(env, resume, |api, _| {
                api.searches.borrow_mut().push_back(Ok(json!([blue()])));
                api.threads.borrow_mut().push_back(Ok(blue()));
            });
            settle().await;
            fixture.submit("Continue in this Blue session").await;
            assert_eq!(
                (fixture.api.run_count(), fixture.api.created.borrow().len()),
                (0, 0)
            );
            assert!(
                fixture.api.cancels.borrow().is_empty()
                    && fixture.api.state_reads.borrow().is_empty()
            );
            assert!(fixture.api.touched.borrow().is_empty());
            assert_eq!((fixture.thread(), users(&fixture)), (None, 0));
            assert!(fixture.error().contains("AutoBot is unavailable"));
            retry(&fixture).await;
            assert_eq!(fixture.api.run_count(), 0);
        })
        .await;
    }
}

#[tokio::test(start_paused = true)]
async fn blocks_a_fresh_prompt_after_a_rate_limited_picker_selection_and_allows_retry() {
    local(async {
        let fixture = fixture(&[], false, |api, checks| {
            checks
                .red
                .borrow_mut()
                .push_back(Error::new("scope required"));
            checks
                .catalog
                .borrow_mut()
                .push_back(Err(Error::new("Assistant lookup failed (429).")));
            api.threads.borrow_mut().push_back(Ok(blue()));
        });
        settle().await;
        fixture.agent.resume(Some("saved-blue"), true);
        settle().await;
        assert_eq!(
            (fixture.assistant(), fixture.thread()),
            ("decepticon".into(), None)
        );
        assert!(fixture.last().contains("verify AutoBot availability"));
        assert!(
            fixture.api.state_reads.borrow().is_empty() && fixture.api.touched.borrow().is_empty()
        );
        fixture.submit("Continue in this Blue session").await;
        assert!(fixture.last().contains("Blue session restore is blocked"));
        assert_eq!(
            (
                users(&fixture),
                fixture.checks.red_calls.get(),
                fixture.api.run_count()
            ),
            (0, 0, 0)
        );
        assert!(fixture.checks.purpose_calls.borrow().is_empty());
        retry(&fixture).await;
        fixture.submit("Continue the restored conversation").await;
        let runs = fixture.api.runs.borrow();
        assert_eq!(runs.len(), 1);
        assert_eq!(
            (runs[0].thread.as_str(), runs[0].assistant.as_str()),
            ("saved-blue", "autobot")
        );
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn requires_explicit_selection_to_clear_the_startup_block_after_a_workspace_change() {
    for failure in [None, Some("Synthetic workspace write failed")] {
        local(async {
            let fixture = fixture(
                &[("DECEPTICON_THREAD_ID", "saved-blue")],
                false,
                |api, checks| {
                    checks
                        .red
                        .borrow_mut()
                        .push_back(Error::new("scope required"));
                    api.threads.borrow_mut().push_back(Ok(blue()));
                },
            );
            settle().await;
            let restore_error = fixture.error();
            assert!(restore_error.contains("AutoBot is unavailable"));
            let commit =
                Box::new(move || ready(failure.map_or(Ok(()), |text| Err(Error::new(text)))));
            assert_eq!(
                fixture.agent.mutate_workspace(commit).await,
                failure.is_none()
            );
            let current = failure.map_or(restore_error, |text| {
                format!("Could not switch mode: {text}")
            });
            fixture.submit("Continue in this Blue session").await;
            assert_eq!((fixture.error(), users(&fixture)), (current.clone(), 0));
            assert!(fixture.last().contains("Blue session restore is blocked"));
            let events = fixture.contents();
            assert!(fixture.select("decepticon").await);
            assert_eq!(
                fixture.error(),
                if failure.is_some() {
                    current
                } else {
                    String::new()
                }
            );
            assert_eq!(
                (fixture.contents(), fixture.checks.red_calls.get()),
                (events, 0)
            );
            fixture.submit("Check authorization").await;
            assert_eq!(*fixture.checks.purpose_calls.borrow(), ["decepticon"]);
            assert_eq!(
                (fixture.checks.red_calls.get(), fixture.error()),
                (1, "scope required".into())
            );
            assert_eq!(
                (fixture.api.created.borrow().len(), fixture.api.run_count()),
                (0, 0)
            );
        })
        .await;
    }
}

#[tokio::test(start_paused = true)]
async fn preserves_the_active_session_when_autobot_is_unavailable_during_selection() {
    let replies: [(Result<Value>, &str); 4] = [
        (
            Ok(json!([{ "graph_id": "decepticon" }])),
            "AutoBot is unavailable",
        ),
        (Ok(json!({})), "verify AutoBot availability"),
        (
            Err(Error::type_error("Synthetic network failure")),
            "verify AutoBot availability",
        ),
        (
            Err(Error::new("Assistant lookup failed (429).")),
            "verify AutoBot availability",
        ),
    ];
    for (reply, message) in replies {
        local(async {
            let fixture = fixture(
                &[("DECEPTICON_THREAD_ID", "saved-plan")],
                false,
                |api, checks| {
                    api.threads.borrow_mut().push_back(Ok(saved(
                        "saved-plan",
                        "soundwave",
                        "/tmp/ws",
                    )));
                    api.threads.borrow_mut().push_back(Ok(blue()));
                    checks.catalog.borrow_mut().push_back(reply);
                },
            );
            settle().await;
            let transcript = fixture.contents();
            fixture.agent.resume(Some("saved-blue"), true);
            settle().await;
            assert_eq!(
                (fixture.assistant(), fixture.thread()),
                ("soundwave".into(), Some("saved-plan".into()))
            );
            assert_eq!(
                (fixture.state(), fixture.question_id().as_deref()),
                ("paused", Some("pending"))
            );
            assert_eq!(fixture.contents()[..transcript.len()], transcript);
            assert!(fixture.last().contains(message));
            assert_eq!(*fixture.api.state_reads.borrow(), ["saved-plan"]);
            assert!(fixture.api.touched.borrow().is_empty());
            fixture.submit("Continue the existing conversation").await;
            let runs = fixture.api.runs.borrow();
            assert_eq!(runs.len(), 1);
            assert_eq!(
                (runs[0].thread.as_str(), runs[0].assistant.as_str()),
                ("saved-plan", "soundwave")
            );
            assert_eq!(runs[0].message(), "Continue the existing conversation");
            assert!(
                fixture.api.created.borrow().is_empty() && fixture.api.cancels.borrow().is_empty()
            );
        })
        .await;
    }
}

#[tokio::test(start_paused = true)]
async fn refuses_an_execution_purpose_response_after_restoring_blue() {
    for method in ["resume", "answer"] {
        local(async {
            let fixture = fixture(
                &[("DECEPTICON_THREAD_ID", "saved-blue")],
                false,
                |api, checks| {
                    api.threads.borrow_mut().push_back(Ok(blue()));
                    checks.catalog.borrow_mut().push_back(Ok(catalog()));
                    checks
                        .purposes
                        .borrow_mut()
                        .push_back(RolePurpose::Execution);
                },
            );
            settle().await;
            fixture.reply(method, "Continue in this Blue session").await;
            assert_eq!(
                (fixture.api.run_count(), fixture.api.created.borrow().len()),
                (0, 0)
            );
            assert!(fixture.api.cancels.borrow().is_empty());
            assert_eq!(*fixture.api.state_reads.borrow(), ["saved-blue"]);
            assert_eq!(fixture.checks.red_calls.get(), 0);
            assert_eq!(
                (fixture.assistant(), fixture.thread()),
                ("autobot".into(), Some("saved-blue".into()))
            );
            assert_eq!(
                (fixture.state(), fixture.question_id().as_deref()),
                ("paused", Some("pending"))
            );
            assert!(
                fixture
                    .error()
                    .contains("AutoBot is unavailable as an observation assistant")
            );
        })
        .await;
    }
}
