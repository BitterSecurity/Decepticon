use super::*;
use crate::internal::health::quantum::{ProbeResult, probe_kg, probe_quantum_protocol};

const PROTOCOL: &str = r#"{"schemaVersion": 1, "runtime": "quantum-rust"}"#;

fn protocol(body: &'static str) -> String {
    serve(move |request| match request.line.as_str() {
        "GET /_decepticon/local/protocol HTTP/1.1" => reply(200, body),
        "GET /ok HTTP/1.1" => reply(200, ""),
        "POST /assistants/search HTTP/1.1" => reply(200, READY),
        _ => reply(404, ""),
    })
}

#[test]
fn protocol_requires_schema_and_runtime() {
    let mut env = clean_env();
    let mut probe = |body| {
        let server = protocol(body);
        env.set("LANGGRAPH_PORT", port(&server));
        let file = settings(&[("LANGGRAPH_PORT", "invalid")]);
        let result = probe_quantum_protocol(&Context::background(), &file);
        (server, result.map_err(|err| err.to_string()))
    };
    assert_eq!(probe(PROTOCOL).1, Ok(()));
    for (body, schema, runtime) in [
        (
            r#"{"schemaVersion":1,"runtime":"langgraph"}"#,
            1,
            "langgraph",
        ),
        (
            r#"{"schemaVersion":2,"runtime":"quantum-rust"}"#,
            2,
            "quantum-rust",
        ),
        ("{}", 0, ""),
    ] {
        let (server, result) = probe(body);
        let want = format!(
            "Quantum protocol identity mismatch at {server}/_decepticon/local/protocol: schemaVersion={schema} runtime=\"{runtime}\""
        );
        assert_eq!(result, Err(want));
    }
    let err = probe("[").1.unwrap_err();
    assert!(
        err.starts_with("Quantum protocol JSON is invalid ("),
        "{err}"
    );
}

#[test]
fn the_agent_api_gets_the_token_of_the_installation() {
    const TOKEN: &str = "DECEPTICON_QUANTUM_API_TOKEN";
    let mut env = clean_env();
    let server = serve(move |request| {
        let token = request.headers.iter().find(|(name, _)| name == "x-api-key");
        match (token, request.line.as_str()) {
            (Some((_, token)), line) if token == "secret" => match line {
                "GET /ok HTTP/1.1" => reply(200, ""),
                "POST /assistants/search HTTP/1.1" => reply(200, READY),
                _ => reply(200, PROTOCOL),
            },
            _ => reply(401, ""),
        }
    });
    env.set("LANGGRAPH_PORT", port(&server));
    let mut probe = |process: Option<&str>, file: &str| {
        match process {
            Some(token) => env.set(TOKEN, token),
            None => env.unset(TOKEN),
        };
        let file = settings(&[(TOKEN, file)]);
        let ctx = Context::background();
        probe_langgraph(&ctx, &file).and_then(|()| probe_quantum_protocol(&ctx, &file))
    };
    probe(None, " secret ").unwrap();
    probe(Some("secret"), "other").unwrap();
    let err = probe(Some(""), "secret").unwrap_err().to_string();
    assert!(err.contains("HTTP 401"), "{err}");
}

/// A Neo4j whose password is `secret`.
fn neo4j(answer: &'static str) -> String {
    serve(move |request| match request.line.as_str() {
        "GET / HTTP/1.1" => reply(200, r#"{"neo4j_version":"5"}"#),
        "POST /db/neo4j/tx/commit HTTP/1.1" => {
            let login = "Basic bmVvNGo6c2VjcmV0";
            let sent = request
                .headers
                .iter()
                .any(|(n, v)| n == "authorization" && v == login);
            assert_eq!(
                request.body,
                r#"{"statements":[{"statement":"RETURN 1 AS ok"}]}"#
            );
            reply(if sent { 200 } else { 401 }, answer)
        }
        _ => reply(404, ""),
    })
}

fn kg(pairs: &[(&str, &str)]) -> ProbeResult {
    probe_kg(&Context::background(), &settings(pairs))
}

#[test]
fn kg_rejects_a_wrong_password() {
    let mut env = clean_env();
    let server = neo4j(r#"{"results":[{"columns":["ok"],"data":[{"row":[1]}]}],"errors":[]}"#);
    env.set("NEO4J_HTTP_PORT", port(&server));
    let endpoint = format!("{server}/db/neo4j/tx/commit");
    let wrong = kg(&[("NEO4J_PASSWORD", "wrong")]);
    let want = format!("Neo4j authenticated query returned HTTP 401 ({endpoint})");
    assert_eq!((wrong.ok, wrong.detail), (false, want));

    let healthy = format!("Neo4j HTTP reachable at {server} and authenticated RETURN 1 succeeded");
    for name in ["NEO4J_PASSWORD", "DECEPTICON_NEO4J_PASSWORD"] {
        let result = kg(&[(name, " secret ")]);
        assert_eq!((result.ok, &result.detail), (true, &healthy), "{name}");
    }
    env.set("NEO4J_PASSWORD", "wrong");
    assert!(!kg(&[("NEO4J_PASSWORD", "secret")]).ok);
    env.set("NEO4J_PASSWORD", "");
    let result = kg(&[("NEO4J_PASSWORD", "wrong")]);
    assert!(result.ok);
    assert!(result.detail.contains("authenticated query skipped"));
}

#[test]
fn kg_reports_query_errors() {
    let mut env = clean_env();
    let server = neo4j(r#"{"errors":[{"message":"no"}]}"#);
    env.set("NEO4J_HTTP_PORT", port(&server))
        .set("NEO4J_PASSWORD", "secret");
    let result = kg(&[]);
    let want = format!("Neo4j authenticated query returned errors ({server}/db/neo4j/tx/commit)");
    assert_eq!((result.ok, result.detail), (false, want));
    let result = kg(&[("DECEPTICON_NEO4J_DATABASE", "../x")]);
    let want = "invalid Neo4j database name \"../x\"".to_string();
    assert_eq!((result.ok, result.detail), (false, want));
}

#[test]
fn kg_treats_unauthorized_discovery_as_failure() {
    let mut env = clean_env();
    let server = serve(|_| reply(401, ""));
    env.set("NEO4J_HTTP_PORT", port(&server));
    let result = kg(&[]);
    let want = format!("Neo4j HTTP returned 401 ({server})");
    assert_eq!((result.ok, result.detail), (false, want));
}

#[test]
fn skillogy_uses_its_health_route() {
    let mut env = clean_env();
    let server = serve(|request| match request.line.as_str() {
        "GET /v1/health HTTP/1.1" => reply(204, ""),
        _ => reply(404, ""),
    });
    env.set("SKILLOGY_REST_PORT", port(&server));
    let probe = |pairs: &[(&str, &str)]| probe_skillogy(&Context::background(), &settings(pairs));
    let healthy = ProbeResult {
        ok: true,
        detail: format!("Skillogy healthy at {server}/v1/health"),
    };
    assert_eq!(probe(&[]), healthy);
    assert_eq!(probe(&[("DECEPTICON_USE_SKILLOGY", "1")]), healthy);
    for off in ["", "0", " False ", "no", "OFF"] {
        let result = probe(&[("DECEPTICON_USE_SKILLOGY", off)]);
        assert_eq!(
            result.detail,
            "Skillogy disabled; filesystem fallback is active"
        );
    }
    env.set("DECEPTICON_USE_SKILLOGY", "1");
    assert_eq!(probe(&[("DECEPTICON_USE_SKILLOGY", "0")]), healthy);
}

#[test]
fn sandbox_is_probed_only_on_this_machine() {
    let mut env = clean_env();
    let server = serve(|request| match request.line.as_str() {
        "GET /healthz HTTP/1.1" => reply(200, ""),
        _ => reply(500, ""),
    });
    let probe =
        |url: &str| probe_host_sandbox(&Context::background(), &settings(&[("SANDBOX_URL", url)]));
    for url in [
        "",
        " ",
        "http://sandbox:8080",
        "https://127.0.0.1:1",
        "http://127.0.0.1.evil:1",
    ] {
        assert_eq!(probe(url), None, "{url}");
    }
    let result = probe(&format!(" {server}// ")).unwrap();
    assert_eq!(
        result.detail,
        format!("sandbox healthy at {server}/healthz")
    );
    let result = probe(&format!("{server}/x")).unwrap();
    let want = format!("sandbox returned HTTP 500 ({server}/x/healthz)");
    assert_eq!((result.ok, result.detail), (false, want));
    env.set("SANDBOX_URL", "");
    assert_eq!(probe(&server), None);
}

#[test]
fn an_oversized_answer_is_refused() {
    let mut env = clean_env();
    let server = serve(|_| reply(200, vec![b' '; (64 << 10) + 1]));
    env.set("SKILLOGY_REST_PORT", port(&server));
    let result = probe_skillogy(&Context::background(), &Env::new());
    let want =
        format!("Skillogy request failed ({server}/v1/health): response exceeds 65536 bytes");
    assert_eq!((result.ok, result.detail), (false, want));
}

#[test]
fn diagnosis_separates_the_failures() {
    let mut env = clean_env();
    let server = protocol(PROTOCOL);
    env.set("LANGGRAPH_PORT", port(&server))
        .set("NEO4J_HTTP_PORT", "1");
    let report = diagnose_quantum_and_kg(&Context::background(), &Env::new());
    assert_eq!(
        (report.ok, report.quantum.ok, report.kg.ok),
        (false, true, false)
    );
    let json = serde_json::to_string(&report).unwrap();
    let want = r#"{"ok":false,"quantum":{"ok":true,"detail":"Quantum runtime quantum-rust schemaVersion 1 and decepticon assistant ready"},"kg":{"ok":false,"detail":"Neo4j HTTP request failed (http://127.0.0.1:1): "#;
    assert!(json.starts_with(want), "{json}");
}
