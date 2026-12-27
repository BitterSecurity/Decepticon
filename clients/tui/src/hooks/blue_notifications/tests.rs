use super::*;
use crate::env::Env;
use serde_json::json;
use std::time::Duration;

type Reply = Box<dyn Fn(&str, usize) -> Result<Value>>;

struct Fixture {
    blue: Rc<BlueNotifications>,
    task: tokio::task::JoinHandle<()>,
    events: Rc<RefCell<Vec<String>>>,
    requests: Rc<RefCell<Vec<String>>>,
    surface: Rc<Cell<bool>>,
}

/// `reply` receives the requested `after` and the number of earlier requests.
fn start(directory: &tempfile::TempDir, reply: Reply) -> Fixture {
    let env = Env::from_pairs([
        (
            "DECEPTICON_STATE_DIR",
            directory.path().to_string_lossy().into_owned(),
        ),
        ("BLUE_MONITOR_URL", "http://blue-monitor:8085/".into()),
    ]);
    let host = Host::new(env).expect("host");
    let events = Rc::new(RefCell::new(Vec::new()));
    let requests = Rc::new(RefCell::new(Vec::new()));
    let surface = Rc::new(Cell::new(true));
    let log = requests.clone();
    let fetch: FetchPage = Box::new(move |url| {
        let query = url
            .strip_prefix("http://blue-monitor:8085/notifications?after=")
            .expect("URL");
        let after = query.strip_suffix("&limit=100").expect("limit").to_owned();
        let result = reply(&after, log.borrow().len());
        log.borrow_mut().push(after);
        Box::pin(async move { result })
    });
    let (feed, gate) = (events.clone(), surface.clone());
    let emit = Box::new(move |message: &str| feed.borrow_mut().push(message.to_owned()));
    let blue = BlueNotifications::new(host, fetch, emit, Box::new(move || gate.get()));
    let task = blue.start();
    Fixture {
        blue,
        task,
        events,
        requests,
        surface,
    }
}

impl Fixture {
    async fn advance(&self, ms: u64) {
        tokio::time::sleep(Duration::from_millis(ms)).await;
    }

    fn events(&self) -> Vec<String> {
        self.events.borrow().clone()
    }
}

fn page(notifications: Value) -> Result<Value> {
    Ok(json!({ "notifications": notifications, "has_more": false }))
}

async fn local<T>(test: impl Future<Output = T>) -> T {
    tokio::task::LocalSet::new().run_until(test).await
}

fn detected(id: &str) -> Value {
    json!([{ "seq": 1, "kind": "detected", "payload": { "id": id, "rule_id": "path_traversal", "severity": "high",
        "evidence": { "method": "GET", "uri": "/?file=../etc/passwd", "status": 404 } } }])
}

#[tokio::test(start_paused = true)]
async fn keeps_raw_detections_out_of_the_feed_and_inserts_the_agent_assessment() {
    local(async {
        let directory = tempfile::tempdir().expect("directory");
        let analysis = "Traversal attempt observed; impact not proven.";
        let assessment = json!([{ "seq": 2, "kind": "assessment", "payload": { "id": "incident-1", "analysis": analysis } }]);
        let fixture = start(&directory, Box::new(move |after, _| match after {
            "0" => page(detected("incident-1")),
            "1" => page(assessment.clone()),
            _ => page(json!([])),
        }));
        fixture.advance(10).await;
        assert_eq!(fixture.events(), Vec::<String>::new());
        assert_eq!((fixture.blue.view().notifications.len(), fixture.blue.view().unread_count), (1, 1));
        fixture.advance(1000).await;
        assert_eq!(fixture.events(), [format!("[Blue Cell investigation] incident incident-1: {analysis}")]);
        assert_eq!(fixture.blue.view().notifications[1].payload.analysis.as_deref(), Some(analysis));
        assert_eq!(fixture.blue.view().unread_count, 2);
        fixture.blue.acknowledge();
        assert_eq!(fixture.blue.view().unread_count, 0);
        fixture.advance(1000).await;
        assert_eq!(fixture.events().len(), 1);
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn does_not_surface_events_when_gated_off_but_still_accumulates_them() {
    local(async {
        let directory = tempfile::tempdir().expect("directory");
        let gap = json!([{ "seq": 1, "kind": "coverage_gap", "payload": { "id": "incident-9" } }]);
        let fixture = start(
            &directory,
            Box::new(move |after, _| page(if after == "0" { gap.clone() } else { json!([]) })),
        );
        fixture.surface.set(false);
        fixture.advance(10).await;
        assert_eq!(fixture.events(), Vec::<String>::new());
        assert_eq!(
            (
                fixture.blue.view().notifications.len(),
                fixture.blue.view().unread_count
            ),
            (1, 1)
        );
        assert_eq!(
            fixture.blue.view().notifications[0].payload.id,
            "incident-9"
        );
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn rehydrates_retained_updates_without_replaying_chat_or_acknowledged_unread_state() {
    local(async {
        let directory = tempfile::tempdir().expect("directory");
        let fail = Rc::new(Cell::new(false));
        let reply = |fail: Rc<Cell<bool>>| -> Reply {
            Box::new(move |_, _| {
                if fail.get() {
                    return Err(Error::type_error("offline"));
                }
                let gap = |seq| json!({ "seq": seq, "kind": "coverage_gap", "payload": { "id": "gap", "reason": "collector_data_loss" } });
                Ok(json!({ "notifications": [gap(1), gap(2)], "next_after": 2, "has_more": false }))
            })
        };
        let first = start(&directory, reply(fail.clone()));
        first.advance(10).await;
        assert_eq!((first.blue.view().notifications.len(), first.blue.view().collector_status), (1, "gap"));
        first.blue.acknowledge();
        fail.set(true);
        first.advance(1000).await;
        assert_eq!(first.blue.view().status, BlueStatus::Disconnected);
        assert_eq!(first.events().len(), 2);
        assert_eq!(first.events()[1], "[Blue Cell] Monitor disconnected: offline");
        first.task.abort();
        fail.set(false);
        let restarted = start(&directory, reply(fail));
        restarted.advance(10).await;
        let kept: Vec<_> = restarted.blue.view().notifications.iter().map(|notice| notice.seq).collect();
        assert_eq!((kept, restarted.blue.view().unread_count), (vec![1], 0));
        assert_eq!(restarted.events(), Vec::<String>::new());
        restarted.advance(1000).await;
        assert_eq!(*restarted.requests.borrow(), ["0", "2"]);
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn restarts_from_zero_when_a_replaced_receiver_has_a_lower_high_water_mark() {
    local(async {
        let directory = tempfile::tempdir().expect("directory");
        let env = Env::from_pairs([("DECEPTICON_STATE_DIR", directory.path().to_string_lossy())]);
        write_blue_cursor(&env, "http://blue-monitor:8085", BlueCursor { after: 99, acknowledged: 99 }).expect("cursor");
        let fixture = start(&directory, Box::new(|after, _| {
            let new = json!([{ "seq": 1, "kind": "detected", "payload": { "id": "new" } }]);
            let notifications = if after == "0" { new } else { json!([]) };
            let next: u64 = after.parse().expect("number");
            Ok(json!({ "notifications": notifications, "next_after": next, "latest_seq": 1, "has_more": false }))
        }));
        fixture.advance(10).await;
        assert_eq!(*fixture.requests.borrow(), ["0", "0"]);
        assert_eq!(fixture.blue.view().notifications[0].payload.id, "new");
        assert_eq!(fixture.blue.view().collector_status, "gap");
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn clears_a_recovered_connection_error_and_marks_disconnected_ai_state_unknown() {
    local(async {
        let directory = tempfile::tempdir().expect("directory");
        let fixture = start(&directory, Box::new(|_, count| match count {
            0 => page(json!([{ "seq": 1, "kind": "assessment", "payload": { "id": "incident", "analysis": "evidence" } }])),
            1 => Err(Error::new("offline")),
            _ => page(json!([])),
        }));
        fixture.advance(10).await;
        assert_eq!(fixture.blue.view().ai_status, "healthy");
        fixture.advance(1000).await;
        assert_eq!((fixture.blue.view().error.as_deref(), fixture.blue.view().ai_status), (Some("offline"), "unknown"));
        fixture.advance(1000).await;
        assert_eq!((fixture.blue.view().status, fixture.blue.view().error.clone()), (BlueStatus::Connected, None));
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn limits_burst_messages_and_retains_only_allowlisted_bounded_text() {
    local(async {
        let directory = tempfile::tempdir().expect("directory");
        let notifications: Vec<Value> = (1..=12)
            .map(|seq| json!({ "seq": seq, "kind": "assessment", "payload": {
                "id": format!("incident-{seq}"), "analysis": format!("\u{1b}[2J{}", "review ".repeat(200)),
                "private_field": "DO_NOT_DISPLAY",
                "evidence": { "method": "GET", "uri": "/health?token=DO_NOT_DISPLAY", "event_seqs": (0..20).collect::<Vec<_>>() },
            } }))
            .collect();
        let fixture = start(&directory, Box::new(move |_, _| page(notifications.clone().into())));
        fixture.advance(10).await;
        let events = fixture.events();
        assert_eq!(events.len(), 6);
        assert!(events[0].contains("7 earlier updates") && events[1].contains("incident-8"));
        assert!(events[5].contains("incident-12") && !events.concat().contains('\u{1b}'));
        let view = fixture.blue.view();
        let payload = &view.notifications[0].payload;
        let evidence = payload.evidence.as_ref().expect("evidence");
        assert_eq!((evidence.uri.as_deref(), evidence.event_seqs.as_ref().map(Vec::len)), (Some("/health"), Some(9)));
        assert!(payload.analysis.as_ref().is_some_and(|text| crate::js::len(text) <= 601));
        assert!(!format!("{view:?}").contains("DO_NOT_DISPLAY"));
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn backs_off_under_repeated_monitor_failures_and_recovers() {
    local(async {
        let directory = tempfile::tempdir().expect("directory");
        let healthy = Rc::new(Cell::new(false));
        let gate = healthy.clone();
        let fixture = start(
            &directory,
            Box::new(move |_, _| {
                if gate.get() {
                    page(json!([]))
                } else {
                    Err(Error::type_error("fetch failed"))
                }
            }),
        );
        let calls = || fixture.requests.borrow().len();
        fixture.advance(31_010).await;
        let failures = calls();
        assert!((3..=8).contains(&failures), "{failures}");
        assert_eq!(fixture.blue.view().status, BlueStatus::Unavailable);
        healthy.set(true);
        fixture.advance(45_000).await;
        assert_eq!(fixture.blue.view().status, BlueStatus::Connected);
        let recovered = calls();
        assert!(recovered > failures);
        fixture.advance(3000).await;
        assert_eq!(calls() - recovered, 3);
        fixture.task.abort();
        let stopped = calls();
        fixture.advance(60_000).await;
        assert_eq!(calls(), stopped);
    })
    .await;
}

#[test]
fn an_invalid_page_reports_the_schema_error() {
    let error = parse_page(&json!({ "notifications": [{ "seq": 1, "kind": "x", "payload": {} }] }))
        .expect_err("invalid");
    let issues: Value = serde_json::from_str(&error.message).expect("issues");
    let paths: Vec<_> = issues
        .as_array()
        .expect("list")
        .iter()
        .map(|issue| issue["path"].to_string())
        .collect();
    assert_eq!(
        paths,
        [
            r#"["notifications",0,"kind"]"#,
            r#"["notifications",0,"payload","id"]"#,
            r#"["has_more"]"#
        ]
    );
}

/// `tests/golden/blue_notifications.json`: text recorded from the original.
#[test]
fn formats_notifications_like_the_original() {
    let golden: Vec<Value> = serde_json::from_str(include_str!(
        "../../../tests/golden/blue_notifications.json"
    ))
    .expect("golden");
    assert!(golden.len() > 20);
    for case in golden {
        let page = json!({ "notifications": [case["notification"]], "has_more": false });
        let page = parse_page(&page).expect("valid notification");
        let notification = &page.notifications[0];
        assert_eq!(format_blue_notification(notification, "en"), case["en"]);
        assert_eq!(format_blue_notification(notification, "ko-KR"), case["ko"]);
        assert_eq!(
            format_blue_notification_details(notification),
            case["details"]
        );
    }
}
