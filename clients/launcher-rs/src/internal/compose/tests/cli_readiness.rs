use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use super::super::cli_readiness::SCRIPT;
use super::*;
use crate::internal::health;
use crate::internal::platform::testserver::{reply, serve, serve_raw};

const READY: &str = r#"[{"graph_id":"decepticon"}]"#;

/// Runs the script on this machine, as the CLI's container would.
fn node(url: &str, timeout: &str) -> go::Output {
    let env = go::environ()
        .into_iter()
        .chain([format!("DECEPTICON_API_URL={url}")])
        .collect();
    Command::new("node", &["-e", SCRIPT, timeout, "1048576"])
        .env(env)
        .combined_output(&Context::background().with_timeout(Duration::from_secs(20)))
}

#[test]
fn script_uses_the_configured_url_and_rejects_invalid_answers() {
    let _env = plain_env();
    let big = "x".repeat(health::MAX_CATALOG_BYTES + 1);
    let other = r#"[{"graph_id":"other","name":"decepticon"}]"#;
    for (name, body, want, status) in [
        ("ready", READY, "", 200),
        ("wrong graph", other, "not registered", 200),
        ("invalid JSON", "broken", "invalid assistant catalog", 200),
        ("unauthorized", "[]", "HTTP 401", 401),
        ("redirect", "[]", "HTTP 302", 302),
        ("oversized", &*big, "exceeds", 200),
    ] {
        let calls = Arc::new(AtomicUsize::new(0));
        let (seen, body) = (Arc::clone(&calls), body.to_string());
        let server = serve(move |request| {
            seen.fetch_add(1, Ordering::SeqCst);
            match request.line.as_str() {
                "GET /custom/ok HTTP/1.1" => reply(status, ""),
                "POST /custom/assistants/search HTTP/1.1" => reply(200, body.clone()),
                line => panic!("wrong request: {line}"),
            }
        });
        let output = node(&format!("{server}/custom/"), "5000");
        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        let result = output
            .result
            .map_err(|err| format!("{err}: {text}"))
            .and_then(|()| {
                health::validate_assistant_catalog(text.as_bytes()).map_err(|err| err.to_string())
            });
        if want.is_empty() {
            assert_eq!(result, Ok(()), "{name}");
            assert_eq!(calls.load(Ordering::SeqCst), 2);
        } else {
            let err = result.unwrap_err();
            assert!(err.contains(want), "{name}: {err}");
        }
    }
}

#[test]
fn script_sends_the_token_to_the_local_api_only() {
    let mut env = plain_env();
    env.set("DECEPTICON_QUANTUM_API_TOKEN", " secret ")
        .set("DECEPTICON_QUANTUM_REMOTE_API_TOKEN", "remote");
    let server = serve(|request| {
        let sent = request.headers.iter().find(|(name, _)| name == "x-api-key");
        match (request.line.starts_with("GET /ok "), sent) {
            (true, None) => reply(200, ""),
            (false, Some((_, token))) if token == "secret" => reply(200, READY),
            _ => reply(401, ""),
        }
    });
    let output = node(&server, "5000");
    assert_eq!(String::from_utf8_lossy(&output.stdout), READY);
    // Credentials in the URL make it no local one, and `fetch` refuses them.
    let output = node(&server.replace("http://", "http://me@"), "5000");
    assert!(output.result.is_err());
}

#[test]
fn script_bounds_a_request_without_answer() {
    let _env = plain_env();
    let (server, requests) = serve_raw(Vec::new(), true);
    let output = node(&server, "1000");
    assert_eq!(output.result.unwrap_err().to_string(), "exit status 1");
    assert_eq!(output.stdout, b"CLI API request timed out\n");
    assert_eq!(requests.lock().unwrap().len(), 1);
}

#[test]
fn probe_honours_cancellation_and_deadline() {
    let _env = plain_env();
    let home = tempfile::tempdir().unwrap();
    // The sleeping grandchild keeps the output open after the kill.
    let compose = scripted(home.path(), "docker", "sleep 30; exit 0");
    let ctx = Context::background().with_timeout(Duration::from_secs(1));
    let start = Instant::now();
    let err = compose.probe_cli(&ctx).unwrap_err();
    assert!(start.elapsed() < Duration::from_secs(2));
    assert_eq!(
        err.to_string(),
        "LangGraph CLI route: context deadline exceeded"
    );

    let (ctx, cancel) = Context::background().with_cancel();
    cancel.cancel();
    let err = compose.probe_cli(&ctx).unwrap_err();
    assert_eq!(err.to_string(), "context canceled");
    assert_eq!(err.kind(), go::ErrorKind::Canceled);
}

#[test]
fn probe_sends_the_script_and_checks_the_catalog() {
    let mut env = plain_env();
    let home = tempfile::tempdir().unwrap();
    let body = format!("{}printf '%s' \"$BODY\"", recorder(home.path()));
    let compose = scripted(home.path(), "docker", &body);
    let ctx = Context::background();
    env.set("BODY", READY);
    compose.probe_cli(&ctx).unwrap();
    let args = std::fs::read_to_string(home.path().join("argv")).unwrap();
    let (_, sent) = args.split_once("\nexec\n-T\ncli\nnode\n-e\n").unwrap();
    let rest = sent.strip_prefix(SCRIPT).unwrap();
    let (millis, limit) = rest.trim().split_once('\n').unwrap();
    assert!(
        (4000..=5000).contains(&millis.parse::<u32>().unwrap()),
        "{millis}"
    );
    assert_eq!(limit, "1048576");

    for body in [r#"[{"graph_id":"other","name":"decepticon"}]"#, "invalid"] {
        env.set("BODY", body);
        let err = compose.probe_cli(&ctx).unwrap_err().to_string();
        assert!(err.starts_with("LangGraph CLI route: "), "{err}");
    }
    let failing = scripted(home.path(), "docker", "echo ' not running ' >&2; exit 1");
    let err = failing.probe_cli(&ctx).unwrap_err();
    let want = "LangGraph CLI route: exit status 1: not running";
    assert_eq!(err.to_string(), want);
}
