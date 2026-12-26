use super::*;
use crate::internal::platform::testenv::TestEnv;
use crate::internal::platform::testserver::{reply, serve};

/// An Ollama with one model per capability list; `null` is an older release
/// that does not report capabilities.
fn ollama(models: &'static [(&'static str, &'static str)]) -> String {
    serve(move |request| match request.line.as_str() {
        "GET /api/tags HTTP/1.1" => {
            let tag = |(name, _): &(&str, &str)| format!(r#"{{"name":" {name} "}}"#);
            let tags: Vec<String> = models.iter().map(tag).collect();
            reply(200, format!(r#"{{"models":[{}]}}"#, tags.join(",")))
        }
        "POST /api/show HTTP/1.1" => {
            let model = models
                .iter()
                .find(|(name, _)| request.body == format!(r#"{{"name":"{name}"}}"#));
            let (_, capabilities) = model.unwrap_or_else(|| panic!("{}", request.body));
            if *capabilities == "missing" {
                return reply(404, "model not found");
            }
            reply(200, format!(r#"{{"capabilities":{capabilities}}}"#))
        }
        line => panic!("{line}"),
    })
}

fn reachable(models: &[&str]) -> OllamaProbe {
    OllamaProbe {
        reachable: true,
        tool_capable_models: models.iter().map(|&model| model.to_owned()).collect(),
    }
}

#[test]
fn only_models_that_call_tools_are_offered() {
    let _env = TestEnv::lock();
    let base = ollama(&[
        ("qwen3-coder:30b", r#"["completion","tools"]"#),
        ("gemma:2b", r#"["completion"]"#),
        ("old-model", "null"),
        ("gone", "missing"),
        ("llama3.2", r#"["tools"]"#),
    ]);
    let expected = reachable(&["qwen3-coder:30b", "llama3.2"]);
    assert_eq!(probe_ollama_for_onboard(&base), expected);
    assert_eq!(probe_ollama_for_onboard(&format!("{base}/")), expected);
}

#[test]
fn an_ollama_without_usable_models_is_still_reachable() {
    let _env = TestEnv::lock();
    assert_eq!(probe_ollama_for_onboard(&ollama(&[])), reachable(&[]));
    let base = ollama(&[("gemma:2b", r#"["completion"]"#)]);
    assert_eq!(probe_ollama_for_onboard(&base), reachable(&[]));
}

#[test]
fn something_else_is_not_an_ollama() {
    let _env = TestEnv::lock();
    let down = OllamaProbe::default();
    assert_eq!(probe_ollama_for_onboard("http://127.0.0.1:1"), down);
    for (status, body) in [(200, "<html>oops</html>"), (500, r#"{"models":[]}"#)] {
        let base = serve(move |_| reply(status, body));
        assert_eq!(probe_ollama_for_onboard(&base), down);
    }
}
