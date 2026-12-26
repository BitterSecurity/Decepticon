//! What each run sends, and which checks block it.

use decepticon_tui::error::Error;
use serde_json::{Value, json};

use crate::local;
use crate::mock::*;

const CONTEXT: [(&str, &str); 4] = [
    ("engagement_name", "eng-abc"),
    ("workspace_path", "/tmp/ws"),
    ("target_type", "web_url"),
    ("target_value", "https://target.example"),
];

fn assert_context(configurable: &Value) {
    for (name, value) in CONTEXT {
        assert_eq!(configurable[name], value);
    }
    assert_eq!(configurable["authorization_confirmed"], true);
}

#[tokio::test(start_paused = true)]
async fn carries_runtime_controls_on_submit_and_continuation() {
    for method in ["resume", "answer"] {
        local(async {
            let controls = [
                ("DECEPTICON_LLM__FALLBACK_MODELS", r#"["openai/fallback"]"#),
                ("DECEPTICON_LLM__EFFORT", "low"),
                ("DECEPTICON_LLM__AUTOCOMPACT", "4096"),
            ];
            let fixture = Fixture::with(&controls, false, |_, _| {});
            fixture.api.play(vec![question("", "Continue?")]);
            fixture.submit("start").await;
            fixture.reply(method, "yes").await;
            let expected = json!({ "fallback_models": ["openai/fallback"], "effort": "low", "autocompact": 4096 });
            let runs = fixture.api.runs.borrow();
            assert_eq!(runs[0].input()["run_controls"], expected);
            assert_eq!(runs[1].command()["update"]["run_controls"], expected);
        })
        .await;
    }
}

#[tokio::test(start_paused = true)]
async fn starts_in_red_when_no_assistant_override_is_configured() {
    local(async {
        let fixture = Fixture::with(&[("DECEPTICON_ASSISTANT_ID", "")], false, |_, _| {});
        assert_eq!(fixture.assistant(), "decepticon");
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn starts_intake_on_its_own_thread_without_approval_or_execution_configuration() {
    local(async {
        let fixture = Fixture::new();
        fixture.api.create_as(&["plan-thread", "intake-thread"]);
        fixture.submit("Plan an authorized review").await;
        assert!(fixture.select("decepticon_intake").await);
        fixture.submit("Assess example.com").await;
        assert_eq!(fixture.thread().as_deref(), Some("intake-thread"));
        assert_eq!(fixture.api.created.borrow().len(), 2);
        let runs = fixture.api.runs.borrow();
        let run = runs.last().expect("run");
        assert_eq!(run.assistant, "decepticon_intake");
        assert_eq!(run.payload.config, None);
        assert_eq!(
            run.input(),
            json!({ "messages": [{ "role": "user", "content": "Assess example.com" }] })
        );
        assert_eq!(fixture.checks.red_calls.get(), 0);
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn blocks_an_environment_selected_intake_prompt_when_the_graph_is_absent() {
    local(async {
        let env = [("DECEPTICON_ASSISTANT_ID", "decepticon_intake")];
        let fixture = Fixture::with(&env, false, |_, checks| {
            checks.graphs.borrow_mut().push_back(Ok(false))
        });
        fixture.submit("Assess example.com").await;
        assert!(fixture.error().contains("is not registered on this server"));
        assert!(fixture.api.created.borrow().is_empty());
        assert_eq!(
            (fixture.api.run_count(), fixture.checks.red_calls.get()),
            (0, 0)
        );
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn isolates_workflow_namespaces_on_submit_and_continuation() {
    for assistant in ["soundwave", "plugin-executor", "autobot"] {
        for method in ["resume", "answer"] {
            local(async {
                let env = [
                    ("DECEPTICON_WORKFLOW_ID", "red-custom"),
                    ("DECEPTICON_WORKFLOW_VERSION", "exec-v2"),
                    ("DECEPTICON_PLANNING_WORKFLOW_ID", "plan-custom"),
                    ("DECEPTICON_PLANNING_WORKFLOW_VERSION", "plan-v3"),
                ];
                let fixture = Fixture::with(&env, false, |_, checks| checks.blue_default.set(true));
                fixture.select(assistant).await;
                fixture.host.set_assistant_override(assistant);
                fixture.api.play(vec![question("", "Continue?")]);
                fixture.submit("start").await;
                fixture.reply(method, "yes").await;
                let runs = fixture.api.runs.borrow();
                assert_eq!(
                    (runs.len(), fixture.checks.purpose_calls.borrow().len()),
                    (2, 2)
                );
                for run in runs.iter() {
                    let config = run.configurable();
                    let expect = |own: &str, value: &str| {
                        if assistant == own {
                            json!(value)
                        } else {
                            Value::Null
                        }
                    };
                    assert_eq!(
                        config["workflow_id"],
                        expect("plugin-executor", "red-custom")
                    );
                    assert_eq!(
                        config["workflow_version"],
                        expect("plugin-executor", "exec-v2")
                    );
                    assert_eq!(
                        config["planning_workflow_id"],
                        expect("soundwave", "plan-custom")
                    );
                    assert_eq!(
                        config["planning_workflow_version"],
                        expect("soundwave", "plan-v3")
                    );
                }
            })
            .await;
        }
    }
}

#[tokio::test(start_paused = true)]
async fn leaves_a_pinned_planning_selector_unset_after_launch_settings_are_removed() {
    for method in ["submit", "resume", "answer"] {
        local(async {
            let env = [
                ("DECEPTICON_PLANNING_WORKFLOW_ID", "plan-custom"),
                ("DECEPTICON_PLANNING_WORKFLOW_VERSION", "plan-v3"),
            ];
            let fixture = Fixture::with(&env, false, |_, _| {});
            fixture.api.play(vec![question("", "Continue?")]);
            fixture.submit("start").await;
            for (name, _) in env {
                fixture.host.env.set(name, "");
            }
            fixture.reply(method, "continue").await;
            let runs = fixture.api.runs.borrow();
            assert_eq!(runs.len(), 2);
            assert_eq!(runs[1].thread, runs[0].thread);
            assert_eq!(
                runs[0].configurable()["planning_workflow_id"],
                "plan-custom"
            );
            assert_eq!(runs[1].configurable().get("planning_workflow_id"), None);
            assert_eq!(
                runs[1].configurable().get("planning_workflow_version"),
                None
            );
        })
        .await;
    }
}

#[tokio::test(start_paused = true)]
async fn rejects_a_version_without_its_workflow_id_before_dispatch() {
    for (assistant, namespace) in [
        ("plugin-executor", "DECEPTICON_WORKFLOW"),
        ("soundwave", "DECEPTICON_PLANNING_WORKFLOW"),
    ] {
        local(async {
            let version = format!("{namespace}_VERSION");
            let fixture = Fixture::with(&[(&version, "v2")], false, |_, _| {});
            fixture.host.set_assistant_override(assistant);
            fixture.submit("start").await;
            assert_eq!(fixture.api.run_count(), 0);
            assert!(
                fixture
                    .error()
                    .contains(&format!("requires {namespace}_ID"))
            );
        })
        .await;
    }
}

#[tokio::test(start_paused = true)]
async fn requires_scope_approval_for_a_plugin_execution_assistant() {
    local(async {
        let fixture = Fixture::new();
        fixture
            .checks
            .red
            .borrow_mut()
            .push_back(Error::new("scope required"));
        fixture.host.set_assistant_override("plugin-executor");
        fixture.submit("start").await;
        assert_eq!(fixture.api.run_count(), 0);
        assert!(fixture.error().contains("scope required"));
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn sends_the_selected_model_through_graph_input_on_set_repeat_change_and_clear() {
    local(async {
        let fixture = Fixture::new();
        let selections = ["auth/gpt-6-luna", "auth/gpt-6-luna", "auth/gpt-6.1-sol", ""];
        for selected in selections {
            fixture.host.set_model_override(selected);
            fixture.submit("hello").await;
        }
        let runs = fixture.api.runs.borrow();
        assert_eq!(runs.len(), selections.len());
        for (run, selected) in runs.iter().zip(selections) {
            assert_eq!(run.input()["model_override"], selected);
            assert_eq!(run.configurable().get("model_override"), None);
        }
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn continuation_updates_the_checkpoint_with_the_current_model_including_clear() {
    for method in ["resume", "answer"] {
        local(async {
            let fixture = Fixture::new();
            for selected in ["auth/gpt-6.1-sol", ""] {
                let stream = fixture.api.control();
                fixture.submit("hello").await;
                emit(&stream, question("", "Continue?")).await;
                drop(stream);
                settle().await;
                assert_eq!(fixture.state(), "paused");
                fixture.host.set_model_override(selected);
                fixture.reply(method, "yes").await;
                let runs = fixture.api.runs.borrow();
                let command = runs.last().expect("run").command();
                assert_eq!(
                    command,
                    json!({ "resume": "yes", "update": { "model_override": selected } })
                );
            }
        })
        .await;
    }
}

#[tokio::test(start_paused = true)]
async fn continuation_carries_the_same_engagement_context_as_the_initial_submit() {
    for method in ["resume", "answer"] {
        local(async {
            let fixture = Fixture::new();
            fixture.api.play(vec![question("", "Continue?")]);
            fixture.submit("hello").await;
            assert_eq!(fixture.state(), "paused");
            fixture.reply(method, "yes").await;
            assert_eq!(fixture.api.run_count(), 2);
            assert_context(&fixture.api.runs.borrow()[1].configurable());
        })
        .await;
    }
}

#[tokio::test(start_paused = true)]
async fn keeps_plan_active_when_a_legacy_engagement_ready_event_arrives() {
    local(async {
        let fixture = Fixture::new();
        let stream = fixture.api.control();
        fixture.submit("hello soundwave").await;
        assert_eq!(fixture.api.runs.borrow()[0].assistant, "soundwave");
        emit(&stream, custom(json!({ "type": "engagement_ready" }))).await;
        assert_eq!(fixture.assistant(), "soundwave");
        assert!(fixture.last().contains("/mode red"));
    })
    .await;
}

/// Covers the original's three legacy handoff cases: the queued message stays in
/// Plan and on its thread, and context travels only in `config.configurable`.
#[tokio::test(start_paused = true)]
async fn keeps_a_queued_plan_message_in_plan_with_context_only_in_configuration() {
    local(async {
        let fixture = Fixture::new();
        let stream = fixture.api.control();
        fixture
            .api
            .create_as(&["thread-soundwave", "thread-decepticon"]);
        fixture.submit("start engagement").await;
        fixture.agent.enqueue("queued follow-up");
        emit(&stream, custom(json!({ "type": "engagement_ready" }))).await;
        assert_eq!(fixture.queued(), ["queued follow-up"]);
        emit(&stream, completed()).await;
        drop(stream);
        settle().await;
        assert_eq!(fixture.queued(), Vec::<String>::new());
        assert_eq!(fixture.api.created.borrow().len(), 1);
        let runs = fixture.api.runs.borrow();
        assert_eq!(runs.len(), 2);
        assert_eq!(
            (runs[1].thread.as_str(), runs[1].assistant.as_str()),
            ("thread-soundwave", "soundwave")
        );
        assert_eq!(runs[1].message(), "queued follow-up");
        for run in runs.iter() {
            let input = run.input().to_string();
            for field in [
                "engagement_name",
                "workspace_path",
                "target_value",
                "authorization_confirmed",
            ] {
                assert!(!input.contains(field));
            }
            assert_context(&run.configurable());
        }
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn preserves_the_thread_across_two_submits() {
    local(async {
        let fixture = Fixture::new();
        for message in ["first", "second"] {
            fixture.api.play(vec![values(json!([]))]);
            fixture.submit(message).await;
            assert_eq!(fixture.state(), "idle");
        }
        let runs = fixture.api.runs.borrow();
        assert_eq!((fixture.api.created.borrow().len(), runs.len()), (1, 2));
        assert_eq!(runs[0].thread, runs[1].thread);
        assert_eq!(fixture.assistant(), "soundwave");
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn keeps_the_interview_on_the_same_thread_after_a_planning_draft() {
    local(async {
        let fixture = Fixture::new();
        fixture
            .api
            .play(vec![custom(json!({ "type": "planning_draft_ready" }))]);
        fixture.submit("prepare plan").await;
        fixture.submit("revise plan").await;
        let runs = fixture.api.runs.borrow();
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].thread, runs[1].thread);
        assert_eq!(runs[1].assistant, "soundwave");
        assert!(fixture.has("Planning draft ready for review"));
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn retains_waiting_messages_without_retrying_them_after_thread_creation_fails() {
    local(async {
        let fixture = Fixture::new();
        let failures = (0..5).map(|_| ready(Err(Error::new("server unavailable"))));
        fixture.api.creates.borrow_mut().extend(failures);
        fixture.agent.submit("initial");
        flush().await;
        fixture.agent.enqueue("queued one");
        fixture.agent.enqueue("queued two");
        settle().await;
        assert_eq!(fixture.queued(), ["queued one", "queued two"]);
        assert_eq!(
            (fixture.api.created.borrow().len(), fixture.api.run_count()),
            (5, 0)
        );
        assert_eq!(fixture.error(), "Connection failed: server unavailable");
        assert!(fixture.has("Connection failed: server unavailable"));
        assert_eq!(fixture.state(), "idle");
        fixture.api.always_complete.set(1);
        fixture.submit("retry initial").await;
        let sent: Vec<Value> = fixture.api.runs.borrow().iter().map(Run::message).collect();
        assert_eq!(sent, ["retry initial", "queued one", "queued two"]);
        assert_eq!(fixture.api.created.borrow().len(), 6);
        assert_eq!(fixture.queued(), Vec::<String>::new());
        assert_eq!(fixture.state(), "idle");
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn retains_waiting_messages_when_the_server_reports_a_streaming_error() {
    local(async {
        let fixture = Fixture::new();
        let stream = fixture.api.control();
        fixture.submit("initial").await;
        fixture.agent.enqueue("waiting");
        emit(
            &stream,
            event("error", json!({ "message": "provider unavailable" })),
        )
        .await;
        drop(stream);
        settle().await;
        assert_eq!(fixture.queued(), ["waiting"]);
        assert_eq!(fixture.api.run_count(), 1);
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn delivers_multiple_queued_messages_in_order_after_editing_and_removal() {
    local(async {
        let fixture = Fixture::new();
        let stream = fixture.api.control();
        fixture.api.always_complete.set(2);
        fixture.submit("initial").await;
        for message in ["first", "remove", "third"] {
            fixture.agent.enqueue(message);
        }
        fixture.agent.remove_queued_message(1);
        fixture.agent.edit_queued_message(1, "edited");
        fixture.agent.edit_queued_message(0, "  ");
        assert_eq!(fixture.queued(), ["first", "edited"]);
        emit(&stream, completed()).await;
        drop(stream);
        settle().await;
        let sent: Vec<Value> = fixture.api.runs.borrow().iter().map(Run::message).collect();
        assert_eq!(sent, ["initial", "first", "edited"]);
        assert_eq!(fixture.queued(), Vec::<String>::new());
    })
    .await;
}

/// Not in the original suite.
#[tokio::test(start_paused = true)]
async fn retries_thread_creation_and_ignores_a_submit_during_a_run() {
    local(async {
        let fixture = Fixture::new();
        let failures = (0..2).map(|_| ready(Err(Error::new("loading"))));
        fixture.api.creates.borrow_mut().extend(failures);
        let _stream = fixture.api.control();
        fixture.submit("first").await;
        fixture.submit("second").await;
        assert_eq!(
            (fixture.api.created.borrow().len(), fixture.api.run_count()),
            (3, 1)
        );
        assert_eq!(
            (fixture.error().as_str(), fixture.state()),
            ("", "streaming")
        );
        assert_eq!(fixture.contents(), ["first"]);
    })
    .await;
}
