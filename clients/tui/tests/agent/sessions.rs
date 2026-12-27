//! Conversations per mode and restored sessions.

use decepticon_tui::error::Error;
use serde_json::json;

use crate::local;
use crate::mock::*;

#[tokio::test(start_paused = true)]
async fn preserves_active_streams_and_queued_prompts_when_a_fresh_conversation_is_requested() {
    local(async {
        let fixture = Fixture::new();
        let _stream = fixture.api.control();
        fixture.submit("active request").await;
        fixture.agent.enqueue("waiting request");
        let thread = fixture.thread();
        fixture.agent.clear_events();
        assert_eq!((fixture.thread(), fixture.state()), (thread, "streaming"));
        assert_eq!(fixture.queued(), ["waiting request"]);
        assert!(fixture.api.cancels.borrow().is_empty());
        assert!(fixture.has("Finish or cancel"));
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn disconnects_the_stream_without_cancelling_server_work_when_the_client_exits() {
    local(async {
        let fixture = Fixture::new();
        let _stream = fixture.api.control();
        fixture.submit("keep server work running").await;
        fixture.agent.dispose();
        assert!(fixture.api.runs.borrow()[0].payload.signal.is_aborted());
        assert!(fixture.api.cancels.borrow().is_empty());
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn starts_a_new_server_thread_after_clearing_an_idle_conversation() {
    local(async {
        let fixture = Fixture::new();
        fixture.submit("first conversation").await;
        fixture.agent.clear_events();
        assert_eq!(fixture.thread(), None);
        assert_eq!(fixture.contents(), Vec::<String>::new());
        fixture.submit("second conversation").await;
        let created = fixture.api.created.borrow();
        assert_eq!(created.len(), 2);
        for (name, value) in [
            ("engagement_name", "eng-abc"),
            ("workspace_path", "/tmp/ws"),
            ("assistantId", "soundwave"),
            ("title", "first conversation"),
        ] {
            assert_eq!(created[0][name], value);
        }
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn keeps_red_and_blue_conversations_separate() {
    local(async {
        let fixture = Fixture::new();
        assert!(fixture.select("decepticon").await);
        fixture.agent.add_system_event("RED-ONLY-EVENT");
        assert!(fixture.select("autobot").await);
        assert_eq!(fixture.assistant(), "autobot");
        assert!(!fixture.has("RED-ONLY-EVENT"));
        fixture.agent.add_system_event("BLUE-ONLY-EVENT");
        assert!(fixture.select("decepticon").await);
        assert_eq!(fixture.contents(), ["RED-ONLY-EVENT"]);
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn keeps_the_current_conversation_when_intake_is_absent_from_the_server() {
    local(async {
        let fixture = Fixture::new();
        fixture.submit("Plan this review").await;
        let thread = fixture.thread();
        fixture.checks.graphs.borrow_mut().push_back(Ok(false));
        let commit = Box::new(|| -> futures::future::LocalBoxFuture<'static, _> {
            panic!("commit must not run")
        });
        assert!(
            !fixture
                .agent
                .select_assistant("decepticon_intake", Some(commit))
                .await
        );
        assert_eq!(
            (fixture.assistant(), fixture.thread()),
            ("soundwave".into(), thread)
        );
        assert!(
            fixture
                .error()
                .contains("Intake graph (decepticon_intake) is not registered")
        );
        assert_eq!(*fixture.checks.graph_calls.borrow(), ["decepticon_intake"]);
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn keeps_a_current_thread_when_an_unavailable_intake_session_cannot_be_restored() {
    local(async {
        let fixture = Fixture::new();
        fixture.submit("Plan this review").await;
        let thread = fixture.thread();
        fixture.api.threads.borrow_mut().push_back(Ok(saved(
            "saved-intake",
            "decepticon_intake",
            "/tmp/ws",
        )));
        fixture.checks.graphs.borrow_mut().push_back(Ok(false));
        fixture.agent.resume(Some("saved-intake"), true);
        settle().await;
        assert_eq!(
            (fixture.assistant(), fixture.thread()),
            ("soundwave".into(), thread)
        );
        assert!(fixture.api.state_reads.borrow().is_empty());
        assert!(
            fixture
                .last()
                .contains("Intake graph (decepticon_intake) is not registered")
        );
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn blocks_startup_restoration_of_an_intake_thread_when_the_server_lacks_its_graph() {
    local(async {
        let fixture = Fixture::with(
            &[("DECEPTICON_THREAD_ID", "saved-intake")],
            false,
            |api, checks| {
                api.threads.borrow_mut().push_back(Ok(saved(
                    "saved-intake",
                    "decepticon_intake",
                    "/tmp/ws",
                )));
                checks.graphs.borrow_mut().push_back(Ok(false));
            },
        );
        settle().await;
        assert_eq!(
            (fixture.thread(), fixture.agent.view().restoring),
            (None, false)
        );
        assert!(fixture.error().starts_with(
            "Session restore failed: Intake graph (decepticon_intake) is not registered"
        ));
        assert!(fixture.api.state_reads.borrow().is_empty());
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn refuses_to_switch_to_blue_when_its_graph_is_not_registered() {
    local(async {
        let fixture = Fixture::new();
        fixture.checks.graphs.borrow_mut().push_back(Ok(false));
        assert!(!fixture.select("autobot").await);
        assert_eq!(fixture.assistant(), "soundwave");
        assert!(fixture.has("not registered on this server"));
        assert!(fixture.error().contains("not registered on this server"));
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn keeps_assistant_and_thread_when_a_paused_transition_commit_fails() {
    local(async {
        let fixture = Fixture::new();
        fixture.submit("start").await;
        let commit = Box::new(|| ready(Err(Error::new("scope changed"))));
        assert!(
            !fixture
                .agent
                .select_assistant("decepticon", Some(commit))
                .await
        );
        assert_eq!(fixture.assistant(), "soundwave");
        fixture.submit("continue").await;
        let runs = fixture.api.runs.borrow();
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].thread, runs[1].thread);
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn restores_the_validated_latest_session_transcript_before_allowing_input() {
    local(async {
        let fixture = Fixture::with(&[], true, |api, _| {
            api.searches.borrow_mut().push_back(Ok(json!([saved("saved", "soundwave", "/tmp/ws")])));
            api.states.borrow_mut().push_back(ready(Ok(json!({
                "values": { "messages": [
                    { "type": "human", "content": "previous request" },
                    { "type": "human", "content": "internal runtime directive",
                        "additional_kwargs": { "decepticon_internal": true } },
                    { "type": "ai", "content": "previous answer" },
                ] },
                "tasks": [{ "interrupts": [{ "value": { "type": "ask_user_question", "id": "restore-q",
                    "question": "Continue?" } }] }],
            }))));
        });
        fixture.agent.submit("too early");
        assert_eq!(fixture.last(), "Session restoration is in progress; retry shortly.");
        settle().await;
        assert_eq!(fixture.thread().as_deref(), Some("saved"));
        assert_eq!((fixture.question_id().as_deref(), fixture.state()), (Some("restore-q"), "paused"));
        assert_eq!(fixture.contents(), ["previous request", "previous answer"]);
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn does_not_reinstate_a_restored_question_when_its_tool_body_replays_on_answer() {
    local(async {
        let fixture = Fixture::with(&[("DECEPTICON_THREAD_ID", "saved-plan")], false, |api, _| {
            let value = json!({ "type": "ask_user_question", "id": "saved-question", "question": "Continue?" });
            let state = json!({ "values": { "messages": [] }, "tasks": [{ "interrupts": [{ "value": value }] }] });
            api.states.borrow_mut().push_back(ready(Ok(state)));
        });
        fixture.api.play(vec![question("saved-question", "Continue?"), completed()]);
        settle().await;
        assert_eq!(fixture.question_id().as_deref(), Some("saved-question"));
        fixture.reply("answer", "Continue").await;
        assert_eq!((fixture.question_id(), fixture.state()), (None, "idle"));
        assert!(fixture.has("Completed"));
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn restores_an_intake_conversation_and_continues_without_red_approval_or_configuration() {
    local(async {
        let fixture = Fixture::with(
            &[("DECEPTICON_THREAD_ID", "saved-intake")],
            false,
            |api, _| {
                api.threads.borrow_mut().push_back(Ok(saved(
                    "saved-intake",
                    "decepticon_intake",
                    "/tmp/ws",
                )));
                api.states.borrow_mut().push_back(ready(Ok(
                    json!({ "tasks": [], "values": { "messages": [
                { "type": "human", "content": "Review example.com" },
                { "type": "ai", "content": "What time window is authorized?" },
            ] } }),
                )));
            },
        );
        settle().await;
        assert_eq!(
            (fixture.assistant(), fixture.thread()),
            ("decepticon_intake".into(), Some("saved-intake".into()))
        );
        assert_eq!(
            fixture.contents(),
            ["Review example.com", "What time window is authorized?"]
        );
        fixture.submit("Tuesday afternoon").await;
        let runs = fixture.api.runs.borrow();
        assert_eq!(
            (runs[0].thread.as_str(), runs[0].assistant.as_str()),
            ("saved-intake", "decepticon_intake")
        );
        assert_eq!(
            runs[0].input(),
            json!({ "messages": [{ "role": "user", "content": "Tuesday afternoon" }] })
        );
        assert_eq!(runs[0].payload.config, None);
        assert_eq!(fixture.checks.red_calls.get(), 0);
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn reports_a_failed_history_lookup_without_claiming_the_session_was_loaded() {
    local(async {
        let fixture = Fixture::new();
        fixture
            .api
            .states
            .borrow_mut()
            .push_back(ready(Err(Error::type_error("Session not found"))));
        fixture.agent.resume(Some("missing-thread"), false);
        settle().await;
        assert_eq!(
            fixture.notices().last().map(String::as_str),
            Some("Could not restore this session: Session not found")
        );
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn keeps_separate_plan_and_red_threads_and_restores_the_plan_transcript() {
    local(async {
        let fixture = Fixture::new();
        fixture.api.create_as(&["interview-thread", "red-thread"]);
        fixture.submit("prepare plan").await;
        assert!(fixture.select("decepticon").await);
        fixture.host.set_assistant_override("decepticon");
        fixture.submit("begin approved Red work").await;
        assert!(!fixture.has("prepare plan"));
        assert_eq!(fixture.assistant(), "decepticon");
        assert!(fixture.select("soundwave").await);
        fixture.host.set_assistant_override("soundwave");
        assert!(fixture.has("prepare plan") && !fixture.has("begin approved Red work"));
        fixture.submit("revise plan").await;
        let runs = fixture.api.runs.borrow();
        let threads: Vec<_> = runs.iter().map(|run| run.thread.as_str()).collect();
        assert_eq!(
            threads,
            ["interview-thread", "red-thread", "interview-thread"]
        );
        assert_eq!(runs[1].assistant, "decepticon");
        assert_eq!(fixture.api.created.borrow().len(), 2);
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn does_not_stream_a_red_message_after_scope_approval_becomes_stale() {
    local(async {
        let fixture = Fixture::new();
        fixture
            .checks
            .red
            .borrow_mut()
            .push_back(Error::new("Red scope changed"));
        assert!(fixture.select("decepticon").await);
        fixture.submit("continue Red work").await;
        assert_eq!((fixture.api.run_count(), fixture.state()), (0, "idle"));
        assert!(fixture.error().contains("Red scope changed"));
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn refuses_restoring_another_session_while_undelivered_messages_remain() {
    local(async {
        let fixture = Fixture::new();
        let stream = fixture.api.control();
        fixture.submit("original").await;
        fixture.agent.enqueue("belongs to original");
        emit(&stream, event("error", json!({ "message": "offline" }))).await;
        drop(stream);
        settle().await;
        let original = fixture.thread();
        fixture.agent.resume(Some("other-thread"), false);
        settle().await;
        assert_eq!(fixture.api.validated.get(), 0);
        assert_eq!(fixture.thread(), original);
        assert_eq!(fixture.queued(), ["belongs to original"]);
        assert!(fixture.last().contains("/queue"));
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn routes_the_next_prompt_to_the_restored_assistant_instead_of_the_previous_override() {
    local(async {
        let fixture = Fixture::new();
        fixture.host.set_assistant_override("decepticon");
        fixture.agent.resume(Some("plan-thread"), false);
        settle().await;
        fixture.submit("continue restored work").await;
        let runs = fixture.api.runs.borrow();
        assert_eq!(
            (runs[0].thread.as_str(), runs[0].assistant.as_str()),
            ("plan-thread", "soundwave")
        );
    })
    .await;
}

/// The original mocks session validation. Here the runtime workspace changes
/// after the real validation accepted the saved one.
#[tokio::test(start_paused = true)]
async fn keeps_a_restored_namespace_with_its_thread_across_modes_and_resets_it_for_a_new_session() {
    local(async {
        let namespace = "DECEPTICON_RUNTIME_WORKSPACE_PATH";
        let fixture = Fixture::with(&[(namespace, "/workspace/eng-abc")], false, |api, _| {
            api.threads.borrow_mut().push_back(Ok(saved(
                "old-web",
                "soundwave",
                "/workspace/eng-abc",
            )));
        });
        fixture.agent.resume(Some("old-web"), false);
        settle().await;
        fixture.host.env.set(namespace, "/workspace");
        fixture.submit("continue old session").await;
        fixture.select("decepticon").await;
        fixture.host.set_assistant_override("");
        fixture.submit("new Red session").await;
        fixture.select("soundwave").await;
        fixture.submit("return to old session").await;
        fixture.agent.clear_events();
        fixture.submit("new Plan session").await;
        let runs = fixture.api.runs.borrow();
        let workspaces: Vec<_> = runs
            .iter()
            .map(|run| run.configurable()["workspace_path"].clone())
            .collect();
        assert_eq!(
            workspaces,
            [
                "/workspace/eng-abc",
                "/workspace",
                "/workspace/eng-abc",
                "/workspace"
            ]
        );
        assert_eq!(
            (runs[0].thread.as_str(), runs[2].thread.as_str()),
            ("old-web", "old-web")
        );
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn restores_a_chosen_conversation_from_pause_without_sending_its_id_to_the_model() {
    local(async {
        let fixture = Fixture::new();
        fixture.api.play(vec![metadata("old-run"), question("pending", "Continue?")]);
        fixture.submit("original").await;
        assert_eq!(fixture.state(), "paused");
        let state = json!({ "values": { "messages": [{ "type": "ai", "content": "Saved answer" }] }, "next": [] });
        fixture.api.states.borrow_mut().push_back(ready(Ok(state)));
        fixture.agent.resume(Some("chosen-thread"), true);
        settle().await;
        assert_eq!(fixture.api.run_count(), 1);
        assert_eq!((fixture.thread().as_deref(), fixture.state()), (Some("chosen-thread"), "idle"));
        assert!(fixture.has("Saved answer"));
        fixture.submit("next message").await;
        let runs = fixture.api.runs.borrow();
        assert_eq!((runs.len(), runs[1].thread.as_str()), (2, "chosen-thread"));
        assert_eq!(runs[1].payload.command, None);
        assert!(fixture.api.cancels.borrow().is_empty());
    })
    .await;
}
