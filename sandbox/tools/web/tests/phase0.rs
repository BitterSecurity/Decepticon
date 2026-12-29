use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

mod support;

use decepticon_sandbox_web::phase0::{
    HttpRequest, HttpResponse, Phase0Client, YtDlpError, YtDlpOutput, YtDlpRequest, route,
};
use decepticon_sandbox_web::safety::{DnsResolver, SafetyPolicy};
use serde_json::{Value, json};

#[derive(Default)]
struct MockClient {
    events: Mutex<VecDeque<Value>>,
    calls: Mutex<Vec<Value>>,
}

impl Phase0Client for MockClient {
    fn get<'a>(
        &'a self,
        request: HttpRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<HttpResponse, String>> + Send + 'a>> {
        Box::pin(async move {
            assert_eq!(
                request.headers,
                &[
                    (
                        "Accept",
                        "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
                    ),
                    ("Accept-Language", "en-US,en;q=0.9,ko;q=0.8"),
                ]
            );
            self.calls.lock().unwrap().push(json!({
                "kind": "http",
                "url": request.url,
                "impersonate": request.impersonate,
                "timeout": request.timeout.as_secs(),
            }));
            let event = self
                .events
                .lock()
                .unwrap()
                .pop_front()
                .expect("HTTP fixture event");
            assert!(event["kind"].is_null(), "expected HTTP event");
            if let Some(error) = event["error"].as_str() {
                return Err(error.to_owned());
            }
            Ok(HttpResponse {
                status: event["status"].as_i64().unwrap(),
                text: event["text"].as_str().unwrap().to_owned(),
            })
        })
    }

    fn yt_dlp<'a>(
        &'a self,
        request: YtDlpRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<YtDlpOutput, YtDlpError>> + Send + 'a>> {
        Box::pin(async move {
            self.calls.lock().unwrap().push(json!({
                "kind": "yt_dlp",
                "url": request.url,
                "timeout": request.timeout.as_secs(),
            }));
            let event = self
                .events
                .lock()
                .unwrap()
                .pop_front()
                .expect("yt-dlp fixture event");
            assert_eq!(event["kind"], "yt_dlp");
            if let Some(error) = event["error"].as_str() {
                return Err(if error == "FileNotFoundError" {
                    YtDlpError::MissingBinary
                } else {
                    YtDlpError::Exception(error.to_owned())
                });
            }
            Ok(YtDlpOutput {
                return_code: event["returncode"].as_i64().unwrap() as i32,
                stdout: event["stdout"].as_str().unwrap().to_owned(),
                stderr: event["stderr"].as_str().unwrap().to_owned(),
            })
        })
    }
}

struct PublicDns;

impl DnsResolver for PublicDns {
    fn resolve(&self, _: &str, _: u16) -> Result<Vec<String>, String> {
        Ok(vec!["8.8.8.8".to_owned()])
    }
}

#[tokio::test]
async fn python_route_cases_match() {
    if support::run_engagement_case_in_child_if_public("python_route_cases_match") {
        return;
    }
    let fixtures: Value = serde_json::from_str(include_str!("fixtures/phase0.json")).unwrap();
    let policy = SafetyPolicy::new(PublicDns, true, false);
    for case in fixtures["routes"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let client = MockClient {
            events: Mutex::new(case["events"].as_array().unwrap().iter().cloned().collect()),
            ..MockClient::default()
        };
        let deny = |_: &str| false;
        let scope = (case["scope"] == "deny").then_some(&deny as &(dyn Fn(&str) -> bool + Sync));
        let result = route(
            &client,
            &policy,
            scope,
            case["url"].as_str().unwrap(),
            Duration::from_secs(12),
        )
        .await;
        if case["error"].is_null() {
            assert_eq!(
                serde_json::to_value(result.unwrap()).unwrap(),
                case["expected"],
                "result {name}"
            );
        } else {
            let error = result.unwrap_err();
            assert_eq!(
                error,
                format!(
                    "{}:{}",
                    case["error"]["type"].as_str().unwrap(),
                    case["error"]["message"].as_str().unwrap()
                ),
                "error {name}"
            );
        }
        assert_eq!(
            json!(*client.calls.lock().unwrap()),
            case["calls"],
            "calls {name}"
        );
        assert!(
            client.events.lock().unwrap().is_empty(),
            "unused events {name}"
        );
    }
}

struct CountDns {
    calls: Arc<AtomicUsize>,
    response: String,
}

impl DnsResolver for CountDns {
    fn resolve(&self, _: &str, _: u16) -> Result<Vec<String>, String> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        Ok(vec![self.response.clone()])
    }
}

#[tokio::test]
async fn roe_precedes_ssrf_and_neither_calls_http() {
    let calls = Arc::new(AtomicUsize::new(0));
    let policy = SafetyPolicy::new(
        CountDns {
            calls: Arc::clone(&calls),
            response: "127.0.0.1".to_owned(),
        },
        false,
        false,
    );
    let client = MockClient::default();
    let deny = |_: &str| false;
    let outcome = route(
        &client,
        &policy,
        Some(&deny),
        "https://reddit.com/r/rust",
        Duration::from_secs(12),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(outcome.attempts.len(), 2);
    assert!(
        outcome
            .attempts
            .iter()
            .all(|attempt| attempt.note == "_PhaseBlocked")
    );
    assert_eq!(calls.load(Ordering::Relaxed), 0);
    assert!(client.calls.lock().unwrap().is_empty());

    let outcome = route(
        &client,
        &policy,
        None,
        "https://reddit.com/r/rust",
        Duration::from_secs(12),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(outcome.attempts.len(), 2);
    assert!(
        outcome
            .attempts
            .iter()
            .all(|attempt| attempt.note == "_PhaseBlocked")
    );
    assert_eq!(calls.load(Ordering::Relaxed), 2);
    assert!(client.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn youtube_is_gated_before_subprocess_callback() {
    if support::run_engagement_case_in_child_if_public(
        "youtube_is_gated_before_subprocess_callback",
    ) {
        return;
    }
    let calls = Arc::new(AtomicUsize::new(0));
    let policy = SafetyPolicy::new(
        CountDns {
            calls: Arc::clone(&calls),
            response: "127.0.0.1".to_owned(),
        },
        false,
        false,
    );
    let client = MockClient::default();
    let outcome = route(
        &client,
        &policy,
        None,
        "https://youtube.com/watch?v=abc",
        Duration::from_secs(12),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(outcome.attempts.len(), 1);
    assert!(outcome.attempts[0].note.starts_with("ssrf_blocked:"));
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    assert!(client.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn explicit_public_policy_never_dispatches_ytdlp() {
    let client = MockClient {
        events: Mutex::new(VecDeque::from([json!({
            "kind": "yt_dlp",
            "error": "unexpected subprocess callback"
        })])),
        ..MockClient::default()
    };
    let policy = SafetyPolicy::public_web(PublicDns);
    let outcome = route(
        &client,
        &policy,
        None,
        "https://youtube.com/watch?v=abc",
        Duration::from_secs(12),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(outcome.attempts.len(), 1);
    assert_eq!(
        outcome.attempts[0].note,
        "yt-dlp is unavailable in public web sessions"
    );
    assert!(client.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn explicit_public_policy_never_dispatches_unprotected_http_client() {
    let client = MockClient::default();
    let policy = SafetyPolicy::public_web(PublicDns);
    let outcome = route(
        &client,
        &policy,
        None,
        "https://www.reddit.com/r/rust/",
        Duration::from_secs(12),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(!outcome.ok);
    assert_eq!(outcome.attempts.len(), 2);
    assert!(
        outcome
            .attempts
            .iter()
            .all(|attempt| { attempt.note == "ssrf_blocked:public_web_transport_unvalidated" })
    );
    assert!(client.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn public_marker_never_dispatches_unprotected_http_with_stale_policy() {
    if std::env::var("DECEPTICON_PHASE0_HTTP_PROBE").as_deref() != Ok("1") {
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "public_marker_never_dispatches_unprotected_http_with_stale_policy",
            ])
            .env("DECEPTICON_PHASE0_HTTP_PROBE", "1")
            .env("DECEPTICON_OPEN_WEB_SESSION", "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let client = MockClient::default();
    let policy = SafetyPolicy::new(PublicDns, true, false);
    let outcome = route(
        &client,
        &policy,
        None,
        "https://www.reddit.com/r/rust/",
        Duration::from_secs(12),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(!outcome.ok);
    assert_eq!(outcome.attempts.len(), 2);
    assert!(
        outcome
            .attempts
            .iter()
            .all(|attempt| { attempt.note == "ssrf_blocked:public_web_transport_unvalidated" })
    );
    assert!(client.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn public_marker_never_dispatches_ytdlp_with_stale_engagement_policy() {
    if std::env::var("DECEPTICON_PHASE0_PUBLIC_PROBE").as_deref() != Ok("1") {
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "public_marker_never_dispatches_ytdlp_with_stale_engagement_policy",
            ])
            .env("DECEPTICON_PHASE0_PUBLIC_PROBE", "1")
            .env("DECEPTICON_OPEN_WEB_SESSION", "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let client = MockClient::default();
    let policy = SafetyPolicy::new(PublicDns, true, false);
    let outcome = route(
        &client,
        &policy,
        None,
        "https://youtube.com/watch?v=abc",
        Duration::from_secs(12),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(outcome.attempts.len(), 1);
    assert_eq!(
        outcome.attempts[0].note,
        "yt-dlp is unavailable in public web sessions"
    );
    assert!(client.calls.lock().unwrap().is_empty());
}
