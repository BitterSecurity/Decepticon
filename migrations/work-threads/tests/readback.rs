mod common;

use std::{
    io::{Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::{Duration, Instant},
};

use common::{fixture, source_bytes};
use decepticon_work_thread_inventory::readback::{StateAccess, ThreadAccess, readback};
use rusqlite::params;

const WORK: &str = "work-11111111-1111-4111-8111-111111111111";
const TARGET: &str = "55555555-5555-4555-8555-555555555555";

fn source(home: &Path) -> (PathBuf, PathBuf) {
    let path = home.join("index.sqlite");
    let connection = fixture(&path);
    for index in 0..102 {
        let work_id = if index == 0 {
            WORK.to_owned()
        } else {
            format!("work-00000000-0000-4000-8000-{index:012}")
        };
        let title = if index < 2 { "same title" } else { "other" };
        connection
            .execute(
                "INSERT INTO works VALUES (?1, ?2, 'interviewing')",
                params![work_id, title],
            )
            .unwrap();
    }
    connection
        .execute(
            "INSERT INTO work_drafts VALUES (?1, '비공개 미제출 초안', 3)",
            [WORK],
        )
        .unwrap();
    drop(connection);
    let token = home.join("api-token");
    std::fs::write(&token, b"synthetic-token\n").unwrap();
    (path, token)
}

struct MockResponse {
    status: u16,
    body: String,
}

fn mock(responses: Vec<MockResponse>) -> (String, thread::JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let handle = thread::spawn(move || {
        let mut requests = Vec::new();
        for response in responses {
            let deadline = Instant::now() + Duration::from_secs(10);
            let mut socket = loop {
                match listener.accept() {
                    Ok((socket, _)) => break socket,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(
                            Instant::now() < deadline,
                            "expected API request was not sent"
                        );
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("mock accept failed: {error}"),
                }
            };
            socket
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut request = Vec::new();
            loop {
                let mut chunk = [0_u8; 1024];
                let length = socket.read(&mut chunk).unwrap();
                assert!(length != 0 && request.len() < 16 * 1024);
                request.extend_from_slice(&chunk[..length]);
                if request.windows(4).any(|window| window == b"\r\n\r\n") {
                    break;
                }
            }
            let request = String::from_utf8(request).unwrap();
            assert!(
                request
                    .to_ascii_lowercase()
                    .contains("x-api-key: synthetic-token\r\n")
            );
            requests.push(request.lines().next().unwrap().to_owned());
            write!(
                socket,
                "HTTP/1.1 {} Test\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                response.status,
                response.body.len(),
                response.body,
            )
            .unwrap();
        }
        requests
    });
    (origin, handle)
}

fn thread_reply() -> MockResponse {
    MockResponse {
        status: 200,
        body: format!(
            r#"{{"thread_id":"{TARGET}","metadata":{{}},"created_at":"2027-01-02T00:00:00Z","updated_at":"2027-01-02T00:00:00Z"}}"#
        ),
    }
}

fn state_reply(checkpoint: bool) -> MockResponse {
    let ref_json = if checkpoint {
        format!(r#"{{"thread_id":"{TARGET}","checkpoint_id":"checkpoint-1"}}"#)
    } else {
        "null".to_owned()
    };
    let id_json = if checkpoint {
        r#""checkpoint-1""#
    } else {
        "null"
    };
    MockResponse {
        status: 200,
        body: format!(
            r#"{{"values":{{}},"next":[],"tasks":[],"checkpoint":{ref_json},"checkpoint_id":{id_json},"parent_checkpoint":null,"parent_checkpoint_id":null}}"#,
        ),
    }
}

#[test]
fn explicit_candidate_uses_only_two_gets_and_preserves_source_and_draft() {
    let home = tempfile::tempdir().unwrap();
    let (source, token) = source(home.path());
    let before = source_bytes(&source);
    let (origin, requests) = mock(vec![thread_reply(), state_reply(false)]);
    let report = readback(&source, WORK, TARGET, &origin, &token).unwrap();
    assert_eq!(report.thread_access, ThreadAccess::Readable);
    assert_eq!(report.state_access, StateAccess::NoCheckpointVisible);
    assert_eq!(report.api_thread_mapping, "unverified");
    assert_eq!(report.account_isolation, "unverified");
    assert_eq!(source_bytes(&source), before);
    assert_eq!(
        requests.join().unwrap(),
        [
            format!("GET /threads/{TARGET} HTTP/1.1"),
            format!("GET /threads/{TARGET}/state HTTP/1.1"),
        ]
    );
    let rendered = serde_json::to_string(&report).unwrap();
    assert!(!rendered.contains("비공개 미제출 초안"));
    assert!(!rendered.contains("synthetic-token"));
    assert!(!rendered.contains("same title"));
}

#[test]
fn distinguishes_visible_checkpoint_from_unavailable_thread_or_state() {
    let home = tempfile::tempdir().unwrap();
    let (source, token) = source(home.path());
    let (origin, requests) = mock(vec![thread_reply(), state_reply(true)]);
    let report = readback(&source, WORK, TARGET, &origin, &token).unwrap();
    assert_eq!(report.state_access, StateAccess::CheckpointVisible);
    assert_eq!(requests.join().unwrap().len(), 2);

    for (status, expected) in [
        (401, ThreadAccess::Unauthorized),
        (403, ThreadAccess::Forbidden),
        (404, ThreadAccess::NotVisibleOrMissing),
    ] {
        let (origin, requests) = mock(vec![MockResponse {
            status,
            body: "{}".into(),
        }]);
        let report = readback(&source, WORK, TARGET, &origin, &token).unwrap();
        assert_eq!(report.thread_access, expected);
        assert_eq!(report.state_access, StateAccess::NotQueried);
        assert_eq!(requests.join().unwrap().len(), 1);
    }
    for (status, expected) in [
        (401, StateAccess::Unauthorized),
        (403, StateAccess::Forbidden),
        (404, StateAccess::NotVisibleOrMissing),
    ] {
        let (origin, requests) = mock(vec![
            thread_reply(),
            MockResponse {
                status,
                body: "{}".into(),
            },
        ]);
        let report = readback(&source, WORK, TARGET, &origin, &token).unwrap();
        assert_eq!(report.thread_access, ThreadAccess::Readable);
        assert_eq!(report.state_access, expected);
        assert_eq!(requests.join().unwrap().len(), 2);
    }
}

#[test]
fn invalid_identity_state_redirect_and_untrusted_origin_fail_closed() {
    let home = tempfile::tempdir().unwrap();
    let (source, token) = source(home.path());
    let before = source_bytes(&source);
    let wrong_thread = MockResponse {
        status: 200,
        body: r#"{"thread_id":"00000000-0000-4000-8000-000000000000"}"#.into(),
    };
    let (origin, requests) = mock(vec![wrong_thread]);
    assert!(readback(&source, WORK, TARGET, &origin, &token).is_err());
    assert_eq!(requests.join().unwrap().len(), 1);

    let wrong_state = MockResponse {
        status: 200,
        body: format!(
            r#"{{"values":{{}},"next":[],"tasks":[],"checkpoint":{{"thread_id":"{TARGET}","checkpoint_id":"a"}},"checkpoint_id":"b","parent_checkpoint":null,"parent_checkpoint_id":null}}"#
        ),
    };
    let (origin, requests) = mock(vec![thread_reply(), wrong_state]);
    assert!(readback(&source, WORK, TARGET, &origin, &token).is_err());
    assert_eq!(requests.join().unwrap().len(), 2);

    let foreign_state = MockResponse {
        status: 200,
        body: r#"{"values":{},"next":[],"tasks":[],"checkpoint":{"thread_id":"00000000-0000-4000-8000-000000000000","checkpoint_id":"a"},"checkpoint_id":"a","parent_checkpoint":null,"parent_checkpoint_id":null}"#.into(),
    };
    let (origin, requests) = mock(vec![thread_reply(), foreign_state]);
    assert!(readback(&source, WORK, TARGET, &origin, &token).is_err());
    assert_eq!(requests.join().unwrap().len(), 2);

    let missing_state = MockResponse {
        status: 200,
        body: r#"{"values":{},"next":[],"tasks":[]}"#.into(),
    };
    let (origin, requests) = mock(vec![thread_reply(), missing_state]);
    assert!(readback(&source, WORK, TARGET, &origin, &token).is_err());
    assert_eq!(requests.join().unwrap().len(), 2);

    let (origin, requests) = mock(vec![
        thread_reply(),
        MockResponse {
            status: 200,
            body: "{".into(),
        },
    ]);
    assert!(readback(&source, WORK, TARGET, &origin, &token).is_err());
    assert_eq!(requests.join().unwrap().len(), 2);

    let (origin, requests) = mock(vec![MockResponse {
        status: 302,
        body: "{}".into(),
    }]);
    assert!(readback(&source, WORK, TARGET, &origin, &token).is_err());
    assert_eq!(requests.join().unwrap().len(), 1);

    for origin in [
        "http://example.com",
        "https://user:password@example.com",
        "https://example.com/api",
        "https://example.com/?q=secret",
    ] {
        assert!(readback(&source, WORK, TARGET, origin, &token).is_err());
    }
    assert_eq!(
        readback(&source, WORK, "not-a-uuid", "http://127.0.0.1:9", &token)
            .unwrap_err()
            .to_string(),
        "invalid target API Thread ID"
    );
    // The fixture inserts indices 1..=101; 99 was an existing Work and made
    // this assertion depend on the external network's response.
    let absent_work = "work-00000000-0000-4000-8000-000000000999";
    assert_eq!(
        readback(&source, absent_work, TARGET, "http://127.0.0.1:9", &token)
            .unwrap_err()
            .to_string(),
        "source Work ID was not found"
    );
    assert_eq!(source_bytes(&source), before);
}

#[test]
fn command_prints_only_unverified_readback() {
    let home = tempfile::tempdir().unwrap();
    let (source, token) = source(home.path());
    let (origin, requests) = mock(vec![thread_reply(), state_reply(false)]);
    let output = Command::new(env!("CARGO_BIN_EXE_work_thread_readback"))
        .args([
            "--source",
            source.to_str().unwrap(),
            "--work-id",
            WORK,
            "--thread-id",
            TARGET,
            "--api-origin",
            &origin,
            "--token-file",
            token.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(requests.join().unwrap().len(), 2);
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["api_thread_mapping"], "unverified");
    assert_eq!(report["account_isolation"], "unverified");
    assert_eq!(report["state_access"], "no_checkpoint_visible");
    assert!(!String::from_utf8_lossy(&output.stdout).contains("synthetic-token"));
}
