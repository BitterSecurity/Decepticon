//! Event rendering: sub-agent identity, live text, status and diagnostics.

use serde_json::{Value, json};

use crate::local;
use crate::mock::*;

fn delegated(kind: &str, session: &str, fields: Value) -> decepticon_tui::api::StreamPart {
    let mut data = json!({ "type": kind, "agent": "recon", "session_id": session });
    data.as_object_mut()
        .expect("object")
        .extend(fields.as_object().cloned().expect("object"));
    custom(data)
}

#[tokio::test(start_paused = true)]
async fn keeps_concurrent_delegated_invocations_independent() {
    for (first_end, last_end) in [("first", "second"), ("second", "first")] {
        local(async {
            let fixture = Fixture::new();
            let stream = fixture.api.control();
            fixture.submit("observe synthetic delegated events").await;
            for event in [
                delegated("subagent_start", "first", json!({ "prompt": "task first" })),
                delegated("subagent_start", "second", json!({ "prompt": "task second" })),
                delegated("subagent_message", "first", json!({ "text": "first only" })),
                delegated("subagent_tool_result", "second", json!({ "tool": "bash", "content": "second bash" })),
                delegated("subagent_tool_result", "first", json!({ "tool": "read_file", "content": "first file" })),
                delegated("background_complete", "second",
                    json!({ "content": "second background", "session": "bash-job", "exit_code": 0 })),
                delegated("subagent_end", first_end, json!({ "error": first_end == "first" })),
            ] {
                emit(&stream, event).await;
            }
            let sessions = fixture.sessions();
            let statuses = [&sessions[0][2], &sessions[1][2]];
            let expected = if first_end == "first" { ["error", "running"] } else { ["running", "completed"] };
            assert_eq!(statuses, expected);
            emit(&stream, delegated("subagent_message", last_end, json!({ "text": format!("{last_end} final") }))).await;
            emit(&stream, delegated("subagent_end", last_end, json!({ "error": last_end == "first" }))).await;
            let contents = |name: &str, own: [&str; 3]| {
                let mut all: Vec<String> = own.iter().map(|text| (*text).into()).collect();
                if last_end == name {
                    all.push(format!("{name} final"));
                }
                all.push("Completed".into());
                all
            };
            assert_eq!(fixture.sessions(), json!([
                ["recon", "task first", "error", 1, contents("first", ["task first", "first only", "first file"])],
                ["recon", "task second", "completed", 1,
                    contents("second", ["task second", "second bash", "second background"])],
            ]));
        })
        .await;
    }
}

#[tokio::test(start_paused = true)]
async fn retains_role_isolation_sequential_invocations_and_legacy_untagged_grouping() {
    local(async {
        let fixture = Fixture::new();
        let start = |agent: &str, session: &str, prompt: &str| {
            custom(json!({ "type": "subagent_start", "agent": agent, "session_id": session, "prompt": prompt }))
        };
        let end = |agent: &str, session: &str, error: bool| {
            custom(json!({ "type": "subagent_end", "agent": agent, "session_id": session, "error": error }))
        };
        fixture.api.play(vec![
            start("recon", "shared", "recon tagged"),
            start("autobot", "shared", "autobot tagged"),
            custom(json!({ "type": "subagent_message", "agent": "autobot", "session_id": "shared", "text": "autobot only" })),
            end("autobot", "shared", true),
            end("recon", "shared", false),
            start("recon", "next", "sequential"),
            end("recon", "next", false),
            custom(json!({ "type": "subagent_start", "agent": "recon", "prompt": "legacy" })),
            custom(json!({ "type": "subagent_message", "agent": "recon", "text": "legacy only" })),
            custom(json!({ "type": "subagent_end", "agent": "recon" })),
        ]);
        fixture.submit("observe synthetic roles").await;
        assert_eq!(fixture.sessions(), json!([
            ["recon", "recon tagged", "completed", 0, ["recon tagged", "Completed"]],
            ["autobot", "autobot tagged", "error", 0, ["autobot tagged", "autobot only", "Completed"]],
            ["recon", "sequential", "completed", 0, ["sequential", "Completed"]],
            ["recon", "legacy", "completed", 0, ["legacy", "legacy only", "Completed"]],
        ]));
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn keeps_malformed_invocation_identities_out_of_valid_and_legacy_sessions() {
    for identity in [
        json!(null),
        json!(""),
        json!("   "),
        json!(1),
        json!(false),
        json!({}),
        json!(["valid"]),
    ] {
        local(async {
            let fixture = Fixture::new();
            let malformed = |fields: Value| {
                let mut data = json!({ "agent": "recon", "session_id": identity });
                data.as_object_mut().expect("object").extend(fields.as_object().cloned().expect("object"));
                custom(data)
            };
            fixture.api.play(vec![
                custom(json!({ "type": "subagent_start", "agent": "recon", "prompt": "legacy" })),
                delegated("subagent_start", "valid", json!({ "prompt": "tagged" })),
                malformed(json!({ "type": "subagent_start", "prompt": "malformed start" })),
                malformed(json!({ "type": "subagent_message", "text": "unassociated output" })),
                malformed(json!({ "type": "subagent_tool_result", "tool": "bash", "content": "unassociated bash" })),
                malformed(json!({ "type": "subagent_end", "error": true })),
                custom(json!({ "type": "subagent_message", "agent": "recon", "text": "legacy output" })),
                delegated("subagent_message", "valid", json!({ "text": "tagged output" })),
            ]);
            fixture.submit("observe malformed synthetic identity").await;
            assert_eq!(fixture.sessions(), json!([
                ["recon", "legacy", "running", 0, ["legacy", "legacy output"]],
                ["recon", "tagged", "running", 0, ["tagged", "tagged output"]],
            ]), "{identity}");
            assert!(fixture.has("unassociated output"));
        })
        .await;
    }
}

#[tokio::test(start_paused = true)]
async fn renders_partial_messages_before_values_and_finalizes_only_their_matching_id() {
    local(async {
        let fixture = Fixture::new();
        let stream = fixture.api.control();
        fixture.submit("stream a response").await;
        let live = |content: &str| json!({ "type": "ai", "id": "live", "content": content });
        let earlier = json!({ "type": "ai", "id": "previous", "content": "Earlier" });
        for (event, text) in [
            (event("messages/partial", json!([live("Hello")])), "Hello"),
            (
                event("messages/partial", json!([live("Hello world")])),
                "Hello world",
            ),
            (values(json!([earlier])), "Hello world"),
            (values(json!([earlier, live("Hello world")])), ""),
            (event("messages/complete", json!([live("Hello world")])), ""),
        ] {
            emit(&stream, event).await;
            assert_eq!(fixture.agent.view().streaming_text, text);
        }
        assert_eq!(
            fixture
                .contents()
                .iter()
                .filter(|text| *text == "Hello world")
                .count(),
            1
        );
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn accepts_message_tuples_and_ignores_malformed_or_child_namespace_chunks() {
    local(async {
        let fixture = Fixture::new();
        let stream = fixture.api.control();
        fixture.submit("tuple response").await;
        let chunk =
            |text: &str| json!([{ "type": "AIMessageChunk", "id": "tuple", "content": text }, {}]);
        emit(&stream, event("messages", chunk("Hi "))).await;
        emit(&stream, event("messages", chunk("there"))).await;
        assert_eq!(fixture.agent.view().streaming_text, "Hi there");
        let child = json!([{ "type": "ai", "id": "child", "content": "Child output" }]);
        emit(&stream, event("messages/partial|child", child)).await;
        emit(&stream, event("messages", json!([null, {}]))).await;
        assert_eq!(fixture.agent.view().streaming_text, "Hi there");
        assert_eq!(fixture.agent.view().error, None);
        emit(
            &stream,
            values(json!([{ "type": "ai", "id": "tuple", "content": "Hi there" }])),
        )
        .await;
        assert_eq!(fixture.agent.view().streaming_text, "");
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn clears_anonymous_partial_output_on_values_and_clears_paused_drafts() {
    local(async {
        let fixture = Fixture::new();
        let stream = fixture.api.control();
        fixture.submit("anonymous response").await;
        emit(&stream, event("messages/partial", json!([{ "type": "ai", "content": "Draft" }]))).await;
        assert_eq!(fixture.agent.view().streaming_text, "Draft");
        emit(&stream, completed()).await;
        assert_eq!(fixture.agent.view().streaming_text, "");
        emit(&stream, event("messages/partial", json!([{ "type": "ai", "id": "question", "content": "Choose" }]))).await;
        let interrupt = json!({ "type": "ask_user_question", "tool_call_id": "q-live", "question": "Choose",
            "options": [{ "label": "One" }] });
        emit(&stream, event("updates", json!({ "__interrupt__": [{ "value": interrupt }] }))).await;
        drop(stream);
        settle().await;
        assert_eq!(fixture.agent.view().streaming_text, "");
        assert_eq!(fixture.state(), "paused");
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn displays_observed_model_routing_provider_usage_and_budget_events() {
    local(async {
        let fixture = Fixture::new();
        fixture.api.play(vec![
            custom(json!({ "type": "runtime_status", "model": "openai/primary", "effort": "low",
                "context_tokens": 100, "autocompact": 4096 })),
            custom(json!({ "type": "model_fallback_engaged", "model": "openai/fallback", "attempt": 1 })),
            custom(json!({ "type": "compact.end" })),
            custom(json!({ "type": "budget_usage", "spent_usd": 0.5, "cap_usd": 1, "used_pct": 50 })),
            custom(json!({ "type": "budget_usage", "spent_usd": "9", "cap_usd": 1, "used_pct": 50 })),
            values(json!([{ "type": "ai", "content": "verified", "response_metadata": { "model_name": "served-model",
                "token_usage": { "prompt_tokens": 120, "total_tokens": 125, "completion_tokens": 5 } } }])),
        ]);
        fixture.submit("start").await;
        let view = fixture.agent.view();
        let status = view.runtime_status.clone().expect("status");
        assert_eq!((status.route.as_str(), status.served_model.as_deref()), ("openai/fallback", Some("served-model")));
        assert_eq!((status.context_tokens, status.estimated), (Some(120.0), false));
        assert_eq!((status.compaction.as_str(), status.fallback_attempt), ("checked", 1.0));
        let budget = view.budget_usage.expect("budget");
        assert_eq!((budget.spent, budget.cap, budget.pct), (0.5, 1.0, 50.0));
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn reports_empty_response_metadata_without_recommending_a_blind_retry() {
    for (reason, diagnosis) in [
        (json!({ "finish_reason": "length" }), "output token limit"),
        (json!({ "stop_reason": "max_tokens" }), "output token limit"),
        (
            json!({ "finish_reason": "content_filter" }),
            "content filter",
        ),
        (json!({ "finish_reason": "stop" }), "cause is unknown"),
        (json!({}), "cause is unknown"),
    ] {
        local(async {
            let fixture = Fixture::new();
            let message = json!({ "type": "ai", "content": "", "response_metadata": reason });
            fixture.api.play(vec![
                metadata("run-empty-response"),
                values(json!([message])),
            ]);
            fixture.submit("hello").await;
            let notices = fixture.notices();
            assert_eq!(notices.len(), 1);
            assert!(notices[0].contains(diagnosis) && notices[0].contains("run-empty-response"));
            assert!(!notices[0].contains("/resume"));
        })
        .await;
    }
}

#[tokio::test(start_paused = true)]
async fn reports_a_server_error_without_a_duplicate_or_lost_connection_notice() {
    local(async {
        let fixture = Fixture::new();
        fixture.api.play(vec![event(
            "error",
            json!({ "message": "Model request exceeds context size" }),
        )]);
        fixture.submit("hello").await;
        assert_eq!(fixture.notices(), Vec::<String>::new());
        assert_eq!(fixture.error(), "Model request exceeds context size");
        assert_eq!(fixture.state(), "idle");
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn reports_invalid_tool_calls_with_or_without_visible_content() {
    for content in ["", "BENIGN_QA_OK"] {
        local(async {
            let fixture = Fixture::new();
            let call =
                json!({ "name": "format_note", "args": "not-json", "error": "Invalid JSON" });
            let message = json!({ "type": "ai", "content": content, "invalid_tool_calls": [call] });
            fixture
                .api
                .play(vec![metadata("run-invalid-tool"), values(json!([message]))]);
            fixture.submit("hello").await;
            let notices = fixture.notices();
            assert_eq!(notices.len(), 1);
            assert!(
                notices[0].contains("invalid tool call") && notices[0].contains("run-invalid-tool")
            );
        })
        .await;
    }
}

/// Not in the original suite: tool results keep their call's name and arguments.
#[tokio::test(start_paused = true)]
async fn shows_tool_calls_results_and_dispatches() {
    local(async {
        let fixture = Fixture::new();
        let stream = fixture.api.control();
        fixture.submit("work").await;
        let calls = json!([
            { "id": "1", "name": "bash", "args": { "command": "id" } },
            { "id": "2", "name": "task", "args": { "description": "scan", "subagent_type": "recon" } },
            { "id": "3", "name": "ls", "args": { "path": "/workspace" } },
        ]);
        let ai = json!({ "type": "ai", "content": "<result>Working</result>", "tool_calls": calls });
        emit(&stream, values(json!([ai]))).await;
        assert_eq!(fixture.agent.view().pending_tool.as_ref().map(|tool| tool.name.clone()), Some("ls".into()));
        let result = |id: &str, status: &str| {
            json!({ "type": "tool", "tool_call_id": id, "content": format!("out {id}"), "status": status })
        };
        emit(&stream, values(json!([ai, result("1", "success"), result("2", "success"), result("3", "error")]))).await;
        let view = fixture.agent.view();
        assert_eq!(view.pending_tool, None);
        let shown: Vec<Value> = view.events[1..].iter().map(|event| {
            json!([event.kind.as_str(), event.content, event.tool_name, event.tool_args, event.status.map(|status| status.as_str())])
        }).collect();
        assert_eq!(Value::from(shown), json!([
            ["ai_message", "Working", null, null, null],
            ["delegate", "scan", null, null, null],
            ["bash_result", "out 1", "bash", { "command": "id" }, "success"],
            ["tool_result", "out 3", "ls", { "path": "/workspace" }, "error"],
        ]));
    })
    .await;
}
