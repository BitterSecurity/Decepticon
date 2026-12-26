use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde::Deserialize;

use super::*;
use crate::internal::platform::testenv::TestEnv;
use crate::internal::platform::testserver::{reply, serve, serve_raw};

#[derive(Deserialize)]
struct Row {
    entered: String,
    models: Option<Vec<String>>,
    error: String,
    model: String,
    changed: bool,
    notice: String,
    warning: String,
}

#[derive(Deserialize)]
struct Golden {
    rows: Vec<Row>,
    urls: BTreeMap<String, [String; 2]>,
}

/// `local_models.json` holds Go's decisions and addresses.
#[test]
fn decisions_and_addresses_match_go() {
    let golden = include_str!("../../../tests/golden/cmd/local_models.json");
    let golden: Golden = serde_json::from_str(golden).unwrap();
    for row in golden.rows {
        let served = row.models.ok_or_else(|| Error::new(row.error));
        let expected = LocalModelResolution {
            model: row.model,
            changed: row.changed,
            notice: row.notice,
            warning: row.warning,
        };
        let result = reconcile(&LM_STUDIO, "http://x/v1", &row.entered, served);
        assert_eq!(result, expected);
    }
    for (base, urls) in golden.urls {
        assert_eq!(
            [lm_studio_models_url(&base), ollama_tags_url(&base)],
            urls,
            "{base:?}"
        );
    }
}

/// A server with this answer to everything, and the requests it got.
fn server(status: u16, body: &'static str) -> (String, Arc<Mutex<Vec<String>>>) {
    let log = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&log);
    let base = serve(move |request| {
        seen.lock().unwrap().push(request.line.clone());
        reply(status, body)
    });
    (base, log)
}

#[test]
fn the_only_loaded_model_is_selected() {
    let _env = TestEnv::lock();
    let (base, log) = server(200, r#"{"data":[{"id":" llama-3.1 "},{"id":" "}]}"#);
    let result = resolve_lmstudio_model(&probe_client(), &format!("{base}/v1"), "guess");
    assert_eq!((&*result.model, result.changed), ("llama-3.1", true));
    assert!(result.notice.contains("llama-3.1") && result.warning.is_empty());
    let result = resolve_lmstudio_model(&probe_client(), &format!("{base}/"), "llama-3.1");
    assert_eq!(result.model, "llama-3.1");
    assert!(!result.changed && result.notice.is_empty() && result.warning.is_empty());
    assert_eq!(*log.lock().unwrap(), ["GET /v1/models HTTP/1.1"; 2]);

    let (base, log) = server(200, r#"{"models":[{"name":"qwen3-coder:30b"}]}"#);
    let result = resolve_ollama_model(&probe_client(), &format!("{base}/v1"), "guess");
    assert_eq!((&*result.model, result.changed), ("qwen3-coder:30b", true));
    assert_eq!(*log.lock().unwrap(), ["GET /api/tags HTTP/1.1"]);
}

#[test]
fn an_unusable_answer_keeps_the_model() {
    let _env = TestEnv::lock();
    for (status, body, expected) in [
        (500, "boom", "answered HTTP 500"),
        (
            200,
            "<html>oops</html>",
            "parse model list: invalid character '<'",
        ),
        (200, r#"{"data":[]}"#, "has no model loaded"),
    ] {
        let (base, _) = server(status, body);
        let result = resolve_lmstudio_model(&probe_client(), &base, "guess");
        assert_eq!((&*result.model, result.changed), ("guess", false));
        assert!(result.warning.contains(expected), "{}", result.warning);
        let unreachable = result.warning.starts_with("could not reach LM Studio at ");
        assert_eq!(unreachable, body != r#"{"data":[]}"#);
    }
    let result = resolve_ollama_model(&probe_client(), "http://127.0.0.1:1", "guess");
    assert_eq!(result.model, "guess");
    assert!(
        result
            .warning
            .starts_with("could not reach Ollama at http://127.0.0.1:1 (")
    );
}

#[test]
fn a_silent_server_does_not_hold_the_wizard() {
    let _env = TestEnv::lock();
    let (base, _) = serve_raw(Vec::new(), true);
    let start = Instant::now();
    let timeout = Duration::from_millis(100);
    assert!(discover(&LM_STUDIO, &probe_client(), &base, timeout).is_err());
    assert!(start.elapsed() < Duration::from_secs(1));
}
