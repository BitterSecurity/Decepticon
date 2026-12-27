use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::*;
use crate::internal::platform::testenv::TestEnv;
use crate::internal::platform::testserver::{reply, serve};

fn port(base: &str) -> &str {
    base.rsplit(':').next().unwrap()
}

fn quantum() -> String {
    serve(|request| match request.line.split(' ').nth(1).unwrap() {
        "/ok" => reply(200, ""),
        "/assistants/search" => reply(200, r#"[{"graph_id":"decepticon"}]"#),
        "/_decepticon/local/protocol" => {
            reply(200, r#"{"schemaVersion":1,"runtime":"quantum-rust"}"#)
        }
        _ => reply(404, ""),
    })
}

/// Accepts the user `neo4j` with the password `secret`.
fn neo4j() -> String {
    serve(|request| {
        if request.line == "GET / HTTP/1.1" {
            return reply(200, "");
        }
        let login = (
            "authorization".to_owned(),
            "Basic bmVvNGo6c2VjcmV0".to_owned(),
        );
        match request.headers.contains(&login) {
            true => reply(200, r#"{"results":[],"errors":[]}"#),
            false => reply(401, ""),
        }
    })
}

fn check<'a>(report: &'a DoctorReport, name: &str) -> Option<&'a DoctorCheck> {
    report.checks.iter().find(|check| check.name == name)
}

#[test]
fn deep_checks_ask_the_host_and_stay_optional() {
    let mut env = TestEnv::lock();
    let home = tempfile::tempdir().unwrap();
    let up = Arc::new(AtomicBool::new(true));
    let skillogy_up = Arc::clone(&up);
    let skillogy = serve(move |request| {
        let healthy = request.line.contains("/v1/health") && skillogy_up.load(Ordering::SeqCst);
        reply(if healthy { 200 } else { 503 }, "")
    });
    let (quantum, neo4j) = (quantum(), neo4j());
    let text = format!(
        "LANGGRAPH_PORT={}\nNEO4J_HTTP_PORT={}\nSKILLOGY_REST_PORT={}\nNEO4J_PASSWORD=secret\nDECEPTICON_USE_SKILLOGY=1\n",
        port(&quantum),
        port(&neo4j),
        port(&skillogy)
    );
    std::fs::write(home.path().join(".env"), text).unwrap();
    env.set("DECEPTICON_HOME", home.path())
        .set("SANDBOX_URL", "http://sandbox:9999");
    for name in ["LANGGRAPH_PORT", "NEO4J_HTTP_PORT", "SKILLOGY_REST_PORT"] {
        env.unset(name);
    }

    let mut report = DoctorReport::default();
    add_deep_runtime_checks(&Context::background(), &mut report, "example-engagement");
    assert!(report.checks.iter().all(|check| !check.required));
    for name in [
        "runtime_quantum",
        "runtime_kg",
        "runtime_skillogy",
        "runtime_engagement",
    ] {
        assert!(check(&report, name).unwrap().ok, "{name}: {report:?}");
    }
    // Only the network of the stack knows this name.
    assert_eq!(check(&report, "runtime_sandbox"), None);
    assert_eq!(
        check(&report, "runtime_engagement").unwrap().detail,
        "engagement example-engagement accepted; scoped KG revision and node counts are unavailable until the Quantum diagnostics port"
    );

    up.store(false, Ordering::SeqCst);
    let mut report = DoctorReport::default();
    add_deep_runtime_checks(&Context::background(), &mut report, "");
    assert!(report.ok);
    assert!(!check(&report, "runtime_skillogy").unwrap().ok);
    assert_eq!(check(&report, "runtime_engagement"), None);
}

#[test]
fn a_missing_configuration_is_reported() {
    let mut env = TestEnv::lock();
    let home = tempfile::tempdir().unwrap();
    env.set("DECEPTICON_HOME", home.path());
    let mut report = DoctorReport::default();
    add_deep_runtime_checks(&Context::background(), &mut report, "engagement");
    let [check] = &report.checks[..] else {
        panic!("{report:?}");
    };
    assert!(check.detail.starts_with("runtime diagnostics skipped: "));
    assert!(report.ok && !check.ok);
}
