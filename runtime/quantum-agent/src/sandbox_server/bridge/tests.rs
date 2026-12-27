use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};

use super::*;

type Seen = Arc<Mutex<Vec<(String, String, String)>>>;

async fn answer(State(seen): State<Seen>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let body = axum::body::to_bytes(body, usize::MAX).await.unwrap();
    let auth = parts.headers.get("authorization");
    seen.lock().unwrap().push((
        format!("{} {}", parts.method, parts.uri),
        auth.map_or("", |value| value.to_str().unwrap()).into(),
        String::from_utf8(body.to_vec()).unwrap(),
    ));
    match parts.uri.path() {
        "/kill_session" => (StatusCode::FOUND, [("location", "/healthz")], "{}").into_response(),
        "/execute" => (StatusCode::UNAUTHORIZED, r#"{"detail": "é"}"#).into_response(),
        "/poll_completion" => "not json".into_response(),
        "/session_log_path" | "/download_files" => {
            format!("\"{}\"", "x".repeat(MAX_MESSAGE_BYTES)).into_response()
        }
        "/upload_files" => format!("\"{}\"", "x".repeat(MAX_DOWNLOAD_BYTES)).into_response(),
        "/start_background" => {
            tokio::time::sleep(Duration::from_secs(5)).await;
            "{}".into_response()
        }
        _ => r#"{"status": "ok"}"#.into_response(),
    }
}

async fn daemon() -> (String, Seen) {
    let seen = Seen::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new().fallback(answer).with_state(seen.clone());
    tokio::spawn(async move { axum::serve(listener, app).await });
    (address, seen)
}

async fn ask(daemon: &str, message: &str) -> Result<String, String> {
    exchange(message.as_bytes(), daemon, Some(b"synthetic")).await
}

#[tokio::test]
async fn requests_carry_the_token_and_replies_their_status() {
    let (daemon, seen) = daemon().await;
    let reply = ask(&daemon, r#"{"path": "/healthz", "body": {"x": 1}}"#).await;
    assert_eq!(
        reply.unwrap(),
        r#"{"status": 200, "body": {"status": "ok"}}"#
    );
    let reply = ask(&daemon, r#"{"path": "/execute", "body": {"command": "é"}}"#).await;
    let expected = r#"{"status": 401, "body": {"detail": "\u00e9"}}"#;
    assert_eq!(reply.unwrap(), expected);
    let seen = seen.lock().unwrap();
    let bearer = "Bearer synthetic".to_owned();
    assert_eq!(
        seen[0],
        ("GET /healthz".into(), bearer.clone(), String::new())
    );
    let body = r#"{"command": "\u00e9"}"#.to_owned();
    assert_eq!(seen[1], ("POST /execute".into(), bearer, body));
}

#[tokio::test]
async fn only_known_operations_and_sane_timeouts_are_sent() {
    let (daemon, seen) = daemon().await;
    for message in [
        r#"{"path": "/execute_tmux"}"#,
        r#"{"path": "/execute?x=1"}"#,
        r#"{"path": "//example.invalid/execute"}"#,
        r#"{"path": 1}"#,
        "{}",
        "[]",
        "{",
        r#"{"path": "/healthz", "timeout": 0}"#,
        r#"{"path": "/healthz", "timeout": -1}"#,
        r#"{"path": "/healthz", "timeout": 3600.5}"#,
        r#"{"path": "/healthz", "timeout": true}"#,
        r#"{"path": "/healthz", "timeout": "5"}"#,
        r#"{"path": "/healthz", "timeout": null}"#,
        r#"{"path": "/healthz", "timeout": NaN}"#,
        r#"{"path": "/healthz", "timeout": 1e999}"#,
        r#"{"path": "/execute", "body": {"x": Infinity}}"#,
    ] {
        assert!(ask(&daemon, message).await.is_err(), "{message}");
    }
    assert!(seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn messages_in_both_directions_are_limited() {
    let (daemon, seen) = daemon().await;
    let large = " ".repeat(MAX_MESSAGE_BYTES + 1);
    let error = ask(&daemon, &large).await.unwrap_err();
    assert_eq!(error, "session request too large");
    // Each character grows sixfold when it is escaped.
    let body = "é".repeat(MAX_MESSAGE_BYTES / 6 + 1);
    let message = json!({"path": "/execute", "body": body}).to_string();
    let error = ask(&daemon, &message).await.unwrap_err();
    assert_eq!(error, "session request too large");
    assert!(seen.lock().unwrap().is_empty());
    for path in ["/session_log_path", "/upload_files"] {
        let error = ask(&daemon, &json!({"path": path}).to_string()).await;
        assert_eq!(error.unwrap_err(), "session response too large");
    }
    let reply = ask(&daemon, r#"{"path": "/download_files"}"#).await;
    assert!(reply.unwrap().len() > MAX_MESSAGE_BYTES);
}

#[tokio::test]
async fn redirects_timeouts_and_foreign_replies_are_not_accepted() {
    let (daemon, seen) = daemon().await;
    let reply = ask(&daemon, r#"{"path": "/kill_session"}"#).await;
    assert_eq!(reply.unwrap(), r#"{"status": 302, "body": {}}"#);
    assert_eq!(seen.lock().unwrap().len(), 1);
    let slow = r#"{"path": "/start_background", "timeout": 0.2}"#;
    assert!(ask(&daemon, slow).await.is_err());
    assert!(
        ask(&daemon, r#"{"path": "/poll_completion"}"#)
            .await
            .is_err()
    );
}
