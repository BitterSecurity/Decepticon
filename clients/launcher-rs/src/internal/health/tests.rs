mod quantum;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;
use crate::internal::platform::testenv::TestEnv;
use crate::internal::platform::testserver::{Reply, reply, serve, serve_raw};

const READY: &str = r#"[{"assistant_id": "abc", "graph_id": "decepticon"}]"#;

/// No setting of the machine reaches the probes.
fn clean_env() -> TestEnv {
    let mut env = TestEnv::lock();
    for name in [
        "LANGGRAPH_PORT",
        "NEO4J_HTTP_PORT",
        "NEO4J_PASSWORD",
        "SKILLOGY_REST_PORT",
        "DECEPTICON_USE_SKILLOGY",
        "SANDBOX_URL",
        "DECEPTICON_STARTUP_TIMEOUT_SECONDS",
    ] {
        env.unset(name);
    }
    env
}

fn port(base: &str) -> &str {
    base.strip_prefix("http://127.0.0.1:").unwrap()
}

fn settings(pairs: &[(&str, &str)]) -> Env {
    let owned = |(name, value): &(&str, &str)| (name.to_string(), value.to_string());
    pairs.iter().map(owned).collect()
}

fn shrunk(timeout: u64) -> Patience {
    Patience {
        timeout: Duration::from_millis(timeout),
        poll: Duration::from_millis(5),
    }
}

fn wait(timeout: u64, base: &str) -> Result<()> {
    let env = settings(&[("LANGGRAPH_PORT", port(base))]);
    wait_within(shrunk(timeout), &Context::background(), |ctx| {
        probe_langgraph(ctx, &env)
    })
}

/// Answers `/ok` and the catalog request; anything else is not found.
fn langgraph(health: u16, status: u16, catalog: impl Into<String>) -> String {
    let catalog = catalog.into();
    serve(move |request| match request.line.as_str() {
        "GET /ok HTTP/1.1" => reply(health, ""),
        "POST /assistants/search HTTP/1.1" => {
            assert_eq!(request.body, r#"{"graph_id":"decepticon","limit":1}"#);
            reply(status, catalog.clone())
        }
        _ => reply(404, ""),
    })
}

#[test]
fn invalid_ports_are_rejected() {
    let _env = clean_env();
    for port in ["0", "65536", "2024@other-host", "not-a-port"] {
        let env = settings(&[("LANGGRAPH_PORT", port)]);
        let err = probe_langgraph(&Context::background(), &env).unwrap_err();
        let want = format!(
            "LangGraph invalid LANGGRAPH_PORT \"{port}\": expected an integer from 1 to 65535"
        );
        assert_eq!(err.to_string(), want);
    }
}

#[test]
fn redirects_are_reported_and_not_followed() {
    let _env = clean_env();
    let followed = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&followed);
    let destination = serve(move |_| {
        seen.fetch_add(1, Ordering::SeqCst);
        reply(200, "")
    });
    let server = serve(move |_| Reply {
        headers: format!("Location: {destination}\r\n"),
        ..reply(302, "")
    });
    let env = settings(&[("LANGGRAPH_PORT", port(&server))]);
    let err = probe_langgraph(&Context::background(), &env).unwrap_err();
    let want = format!("LangGraph /ok returned HTTP 302 ({server}/ok)");
    assert_eq!(err.to_string(), want);
    assert_eq!(followed.load(Ordering::SeqCst), 0);
}

#[test]
fn check_retries_until_the_graph_is_registered() {
    let _env = clean_env();
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&calls);
    let server = serve(move |request| {
        if request.line.contains("/ok") {
            return reply(200, "");
        }
        match seen.fetch_add(1, Ordering::SeqCst) {
            0 | 1 => reply(200, "[]"),
            _ => reply(200, READY),
        }
    });
    wait(5000, &server).unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 3);
}

#[test]
fn a_probe_reports_the_phase_that_failed() {
    let _env = clean_env();
    let big = "x".repeat(MAX_CATALOG_BYTES + 1);
    let missing = "LangGraph /ok responds but decepticon assistant is not registered (";
    let other = r#"[{"graph_id":"other","name":"decepticon"}]"#;
    for (health, status, catalog, want) in [
        (503, 200, READY, "LangGraph /ok returned HTTP 503 ("),
        (
            200,
            401,
            "[]",
            "LangGraph /assistants/search returned HTTP 401 (",
        ),
        (200, 200, "[]", missing),
        (200, 200, other, missing),
        (
            200,
            200,
            "not-json",
            "LangGraph invalid assistant catalog: invalid character",
        ),
        (
            200,
            200,
            &*big,
            "LangGraph assistant catalog exceeds 1048576 bytes (",
        ),
    ] {
        let server = langgraph(health, status, catalog);
        let env = settings(&[("LANGGRAPH_PORT", port(&server))]);
        let err = probe_langgraph(&Context::background(), &env).unwrap_err();
        assert!(err.to_string().starts_with(want), "{err}");
    }
}

#[test]
fn a_timeout_names_the_last_observation() {
    let _env = clean_env();
    let server = langgraph(503, 200, READY);
    let err = wait(900, &server).unwrap_err().to_string();
    let want = format!(
        "LangGraph readiness timed out after 0s; last observation: LangGraph /ok returned HTTP 503 ({server}/ok); inspect the selected consumer route and `decepticon doctor --json`"
    );
    assert_eq!(err, want);
}

#[test]
fn check_bounds_a_request_without_answer() {
    let _env = clean_env();
    let (server, _) = serve_raw(Vec::new(), true);
    let started = Instant::now();
    let err = wait(60, &server).unwrap_err().to_string();
    assert!(err.contains("LangGraph host request failed (GET "), "{err}");
    assert!(started.elapsed() < Duration::from_secs(1));
}

#[test]
fn a_cut_off_probe_does_not_hide_the_last_observation() {
    let mut tries = 0;
    let err = wait_within(shrunk(60), &Context::background(), |ctx| {
        tries += 1;
        if tries == 1 {
            return Err(Error::new("first"));
        }
        ctx.sleep(Duration::from_secs(5))
    });
    assert!(
        err.unwrap_err()
            .to_string()
            .contains("last observation: first;")
    );
}

#[test]
fn check_langgraph_accepts_a_ready_stack() {
    let _env = clean_env();
    let server = langgraph(200, 200, READY);
    let env = settings(&[("LANGGRAPH_PORT", port(&server))]);
    check_langgraph(&env).unwrap();
}

#[test]
fn startup_timeout_comes_from_the_environment() {
    let mut env = clean_env();
    for (value, want) in [
        ("", "1m0s"),
        ("5", "5s"),
        ("600", "10m0s"),
        ("3725", "1h2m5s"),
        ("0", "1m0s"),
        ("-1", "1m0s"),
        ("5s", "1m0s"),
    ] {
        env.set("DECEPTICON_STARTUP_TIMEOUT_SECONDS", value);
        assert_eq!(duration_text(LANGGRAPH.adjusted().timeout), want, "{value}");
    }
}

#[test]
fn litellm_needs_its_readiness_route() {
    let server = serve(|request| match request.line.as_str() {
        "GET /health/readiness HTTP/1.1" => reply(200, ""),
        _ => reply(404, ""),
    });
    check_litellm(&settings(&[("LITELLM_PORT", port(&server))])).unwrap();
}

#[test]
fn neo4j_needs_any_answer_below_500() {
    let server = serve(|_| reply(401, ""));
    check_neo4j(&settings(&[("NEO4J_HTTP_PORT", port(&server))])).unwrap();
    let server = serve(|_| reply(503, ""));
    let below = |status| (200..500).contains(&status);
    let err = poll("Neo4j", "1", shrunk(20), &server, below).unwrap_err();
    assert_eq!(err.to_string(), "Neo4j not ready after 0s (port 1)");
}

#[test]
fn the_process_environment_selects_the_port_as_in_compose() {
    let mut env = clean_env();
    let server = langgraph(200, 200, READY);
    let ctx = Context::background();
    env.set("LANGGRAPH_PORT", port(&server));
    let file = settings(&[("LANGGRAPH_PORT", "invalid-file-port")]);
    probe_langgraph(&ctx, &file).unwrap();

    env.set("LANGGRAPH_PORT", "invalid-process-port");
    let file = settings(&[("LANGGRAPH_PORT", port(&server))]);
    let err = probe_langgraph(&ctx, &file).unwrap_err().to_string();
    assert!(err.contains("invalid LANGGRAPH_PORT"), "{err}");

    env.set("LANGGRAPH_PORT", "");
    let (ctx, cancel) = ctx.with_cancel();
    cancel.cancel();
    let file = settings(&[("LANGGRAPH_PORT", "invalid-file-port")]);
    let err = probe_langgraph(&ctx, &file).unwrap_err().to_string();
    assert!(err.contains("http://127.0.0.1:2024/ok"), "{err}");
}
