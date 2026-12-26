//! Graph registration, role purpose and Blue readiness;
//! ported from `assistantGraph.test.ts` and `rolePurpose.test.ts`.

use std::rc::Rc;

use decepticon_tui::commands::assistant_graph::assistant_graph_registered;
use decepticon_tui::commands::blue::service::blue_monitor_ready;
use decepticon_tui::commands::role_purpose::role_purpose;
use serde_json::json;

use crate::common::{Server, reply_json};
use crate::host;
use crate::screen::{Screen, run};

#[tokio::test]
async fn finds_a_graph_only_in_a_successful_well_formed_listing() {
    for (status, payload, expected) in [
        (
            200,
            json!([{ "graph_id": "decepticon" }, { "graph_id": "autobot" }]),
            true,
        ),
        (
            200,
            json!([{ "graph_id": "decepticon" }, { "graph_id": "soundwave" }]),
            false,
        ),
        (200, json!([]), false),
        (404, json!({ "detail": "Not Found" }), false),
        (404, json!([{ "graph_id": "autobot" }]), false),
        (200, json!({ "graph_id": "autobot" }), false),
    ] {
        let server = Server::start(move |_| reply_json(status, &payload)).await;
        let registered = assistant_graph_registered(&host(&[]), "autobot", &server.url).await;
        assert_eq!(registered, Ok(expected));
        let requests = server.requests();
        assert_eq!(
            (requests[0].method.as_str(), requests[0].url.as_str()),
            ("POST", "/assistants/search")
        );
        assert_eq!(
            requests[0].json(),
            json!({ "graph_id": "autobot", "limit": 10 })
        );
    }
}

#[tokio::test]
async fn reads_the_role_purpose_and_fails_closed() {
    for purpose in [
        "execution",
        "planning",
        "observation",
        "intake",
        "unknown",
        "unavailable",
    ] {
        let status = if purpose == "unavailable" { 404 } else { 200 };
        let server = Server::start(move |_| {
            reply_json(
                status,
                &json!({ "role": "plugin/role", "purpose": purpose }),
            )
        })
        .await;
        let result = role_purpose(&host(&[]), "plugin/role", &server.url).await;
        assert_eq!(
            server.requests()[0].url,
            "/_decepticon/roles/plugin%2Frole/purpose"
        );
        match purpose {
            "unknown" => assert!(
                result
                    .expect_err("unknown")
                    .message
                    .contains("execution is blocked")
            ),
            "unavailable" => assert!(result.expect_err("unavailable").message.contains("(404)")),
            _ => assert_eq!(result.expect("purpose").as_str(), purpose),
        }
        if status == 200 {
            assert!(
                role_purpose(&host(&[]), "other", &server.url)
                    .await
                    .is_err()
            );
        }
    }
}

#[tokio::test]
async fn blue_needs_both_the_monitor_and_the_sensor() {
    let up = Server::start(|_| reply_json(200, &json!({}))).await;
    let down = Server::start(|_| reply_json(503, &json!({}))).await;
    for (monitor, sensor, ready) in [(&up, &up, true), (&up, &down, false), (&down, &up, false)] {
        let host = host(&[
            ("BLUE_MONITOR_URL", &monitor.url),
            ("BLUE_SENSOR_URL", &sensor.url),
        ]);
        assert_eq!(blue_monitor_ready(&host).await, ready);
    }
    assert_eq!(up.requests()[0].url, "/metrics");
}

/// From `convenience.test.ts`.
#[tokio::test]
async fn shows_the_workspace_and_the_process_directory() {
    let screen = Rc::new(Screen::new(host(&[(
        "DECEPTICON_WORKSPACE_PATH",
        "/workspace/example",
    )])));
    run(&screen, "/pwd").await;
    let directory = std::env::current_dir().expect("directory");
    let expected = format!(
        "Target workspace: /workspace/example\nCLI process directory: {}",
        directory.display()
    );
    assert_eq!(screen.last_event(), expected);
}
