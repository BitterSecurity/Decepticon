//! The Blue inbox through the screen's local commands; ported from
//! `blueInbox.test.tsx`.
#![cfg(unix)]

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use decepticon_tui::commands::types::LocalCommand;
use decepticon_tui::error::Error;
use decepticon_tui::hooks::agent::Agent;
use decepticon_tui::hooks::blue_notifications::{BlueNotifications, BlueStatus};
use decepticon_tui::hooks::local_commands::LocalCommands;
use decepticon_tui::hooks::service_status::ServiceStatus;
use decepticon_tui::types::EventKind;
use serde_json::{Value, json};

use crate::common::{Server, reply_json};
use crate::host;

struct Fixture {
    local: Rc<LocalCommands>,
    sensor: Server,
}

/// A client whose Blue feed already holds the given updates.
async fn fixture(
    state: &tempfile::TempDir,
    sensor: (u16, Value),
    updates: Option<Value>,
) -> Fixture {
    let sensor = Server::start(move |_| reply_json(sensor.0, &sensor.1)).await;
    let host = host(&[
        ("DECEPTICON_STATE_DIR", &state.path().to_string_lossy()),
        ("DECEPTICON_ENGAGEMENT", "review"),
        ("DECEPTICON_WORKSPACE_PATH", "/workspace/review"),
        ("BLUE_SENSOR_URL", &sensor.url),
    ]);
    // Without updates the monitor answers once and then disconnects.
    let online = updates.is_some();
    let page = json!({ "notifications": updates.unwrap_or_else(|| json!([])), "has_more": false });
    let answered = Cell::new(false);
    let fetch = Box::new(move |_| {
        let lost = answered.replace(true) && !online;
        let result = if lost {
            Err(Error::new("offline"))
        } else {
            Ok(page.clone())
        };
        Box::pin(std::future::ready(result)) as _
    });
    let blue = BlueNotifications::new(host.clone(), fetch, Box::new(|_| {}), Box::new(|| false));
    let polling = blue.start();
    let expected = if online {
        BlueStatus::Connected
    } else {
        BlueStatus::Disconnected
    };
    while blue.view().status != expected {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    polling.abort();
    let agent = Agent::live(host.clone());
    let connection = Rc::new(Cell::new(ServiceStatus::Connected));
    let refuse = Box::new(|| panic!("Review must not open a session."));
    Fixture {
        local: LocalCommands::new(host, agent, blue, connection, refuse),
        sensor,
    }
}

impl Fixture {
    async fn run(&self, command: LocalCommand, args: &str) -> String {
        let before = self.local.agent.view().events.len();
        self.local.run(command, args).await;
        self.since(before)
    }

    fn since(&self, start: usize) -> String {
        let agent = self.local.agent.view();
        let texts = agent.events[start..].iter().map(|event| {
            assert_eq!(event.kind, EventKind::System);
            event.content.clone()
        });
        texts.collect::<Vec<_>>().join("\n")
    }

    async fn pick(&self, index: usize) -> String {
        let picker = self.local.picker().expect("picker");
        let before = self.local.agent.view().events.len();
        (picker.on_select)(picker.options[index].value.clone())
            .await
            .expect("selection");
        self.since(before)
    }

    fn labels(&self) -> Vec<String> {
        let picker = self.local.picker().expect("picker");
        picker
            .options
            .iter()
            .map(|option| option.label.clone())
            .collect()
    }
}

fn notices() -> Value {
    json!([
        { "seq": 1, "kind": "detected", "payload": { "id": "incident-a", "severity": "high", "rule_id": "policy-drift" } },
        { "seq": 2, "kind": "coverage_gap", "payload": { "id": "collector" } },
        { "seq": 3, "kind": "watch_alert", "payload": { "id": "incident-b", "severity": "low" } },
        { "seq": 4, "kind": "coverage_restored", "payload": { "id": "collector" } },
        { "seq": 5, "kind": "assessment", "payload": { "id": "incident-a", "analysis": "Review pending." } },
    ])
}

async fn local(test: impl Future<Output = ()>) {
    tokio::task::LocalSet::new().run_until(test).await;
}

#[tokio::test]
async fn opens_a_grouped_timeline_and_keeps_a_saved_incident_after_reopening() {
    local(async {
        let state = tempfile::tempdir().expect("directory");
        let healthy = json!({ "latest_seq": 0, "collector_available": true });
        let first = fixture(&state, (200, healthy.clone()), Some(notices())).await;
        assert_eq!(first.local.blue.view().unread_count, 5);
        let status = first.run(LocalCommand::BlueInbox, "inbox").await;
        assert_eq!(
            status,
            "Blue monitor: connected · Sensor: connected · Collector: ready"
        );
        assert_eq!(first.local.blue.view().unread_count, 0);
        let picker = first.local.picker().expect("picker");
        assert!(picker.title.contains("Blue incident inbox"));
        assert_eq!(first.labels()[0], "HIGH · policy-drift");
        assert_eq!(first.labels()[1], "Coverage · coverage restored");
        assert_eq!(
            picker.options[0].description.as_deref(),
            Some("incident-a · latest #5 · 2 updates")
        );
        assert_eq!(
            picker.options[2].description.as_deref(),
            Some("incident-b · latest #3 · 1 update")
        );
        let details = first.pick(0).await;
        assert!(
            details.contains("Review pending.") && details.contains("/blue bookmark incident-a")
        );
        assert!(details.find("#1 · detected") < details.find("#5 · assessment"));
        let saved = first
            .run(LocalCommand::BlueInbox, "bookmark incident-a")
            .await;
        assert_eq!(saved, "Blue bookmark saved: incident-a.");
        let unknown = first
            .run(LocalCommand::BlueInbox, "bookmark incident-z")
            .await;
        assert_eq!(
            unknown,
            "/blue: Only an incident in the retained Blue timeline can be bookmarked."
        );
        assert_eq!(first.sensor.requests().len(), 1);
        first.run(LocalCommand::BlueInbox, "inbox").await;
        assert_eq!(first.labels()[0], "★ HIGH · policy-drift");

        let reopened = fixture(&state, (200, healthy), None).await;
        assert_eq!(reopened.run(LocalCommand::BlueInbox, "bookmarks").await, "");
        let picker = reopened.local.picker().expect("picker");
        assert!(picker.title.contains("Blue bookmarks"));
        assert_eq!(
            picker.options[0].description.as_deref(),
            Some("incident-a · timeline not retained")
        );
        let details = reopened.pick(0).await;
        assert!(
            details.contains("No retained timeline details")
                && details.contains("/blue unbookmark incident-a")
        );
        assert!(reopened.sensor.requests().is_empty());
    })
    .await;
}

#[tokio::test]
async fn bounds_the_alert_timeline_and_reports_missing_collection() {
    local(async {
        let state = tempfile::tempdir().expect("directory");
        let updates: Vec<Value> = (1..=10)
            .map(|seq| {
                json!({ "seq": seq, "kind": "assessment",
                    "payload": { "id": "incident-a", "analysis": format!("review step {seq}") } })
            })
            .collect();
        let view = fixture(&state, (503, json!({})), Some(updates.into())).await;
        let shown = view.run(LocalCommand::Alerts, "incident-a").await;
        for expected in [
            "Showing the latest 8 of 10 retained updates",
            "#3 · assessment",
            "#10 · assessment",
            "Sensor: unavailable · Collector: unknown",
        ] {
            assert!(shown.contains(expected), "{expected}");
        }
        assert!(!shown.contains("#2 · assessment"));

        let empty = fixture(&state, (200, json!({ "latest_seq": 0 })), Some(json!([]))).await;
        let shown = empty.run(LocalCommand::BlueInbox, "inbox").await;
        for expected in [
            "No Blue updates in the retained timeline",
            "Blue monitor: connected · Sensor: connected · Collector: unknown",
            "Coverage may be incomplete",
        ] {
            assert!(shown.contains(expected), "{expected}");
        }
        assert!(empty.local.picker().is_none());

        let offline = fixture(&state, (503, json!({})), None).await;
        let shown = offline.run(LocalCommand::BlueInbox, "inbox").await;
        assert!(shown.contains("Blue monitor: disconnected"));
        assert!(shown.contains("No retained Blue updates; the monitor cannot be reached."));
        let usage = offline.run(LocalCommand::BlueInbox, "bookmark ../x").await;
        assert!(usage.starts_with("Usage: /blue inbox"));
    })
    .await;
}
