use std::sync::{Arc, Mutex};

use super::*;
use crate::internal::platform::testserver::{reply, serve};

const REAL_KEY: &str = "sk-ant-api03-AbCdEfGhIjKlMnOpQrStUvWxYz0123456789";

fn env(pairs: &[(&str, &str)]) -> Env {
    let pairs = pairs.iter();
    pairs
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect()
}

fn input<'a>(methods: &'a [&'a str], env: &'a Env) -> GateInput<'a> {
    GateInput {
        methods,
        env,
        home_dir: "",
        lm_studio: None,
        ollama_probe: None,
        ollama: None,
        custom: None,
        ollama_cloud: None,
    }
}

/// Judges answers in a home directory without credential files.
fn judge(input: GateInput<'_>) -> Verdict {
    let home = tempfile::tempdir().unwrap();
    let home_dir = home.path().to_str().unwrap();
    evaluate(&GateInput { home_dir, ..input })
}

fn has(problems: &[String], text: &str) -> bool {
    problems.iter().any(|problem| problem.contains(text))
}

#[test]
fn a_subscription_without_a_token_blocks_alone() {
    let settings = env(&[("DECEPTICON_AUTH_CLAUDE_CODE", "true")]);
    let verdict = judge(input(&["anthropic_oauth"], &settings));
    assert!(has(&verdict.problems, "no usable model provider"));
    assert!(has(&verdict.problems, "  anthropic_oauth: "));
}

#[test]
fn a_subscription_without_a_token_warns_beside_a_key() {
    let settings = env(&[
        ("DECEPTICON_AUTH_CLAUDE_CODE", "true"),
        ("ANTHROPIC_API_KEY", REAL_KEY),
    ]);
    let verdict = judge(input(&["anthropic_oauth", "anthropic_api"], &settings));
    assert_eq!(verdict.problems, [""; 0]);
    assert_eq!(verdict.warnings.len(), 1);
    assert!(verdict.warnings[0].starts_with("anthropic_oauth is selected"));
}

#[test]
fn minimax_serves_every_profile() {
    for profile in ["eco", "max"] {
        let settings = env(&[
            ("MINIMAX_API_KEY", "eyJ-shaped-or-not-just-long-enough"),
            ("DECEPTICON_AUTH_PRIORITY", "minimax_api"),
            ("DECEPTICON_MODEL_PROFILE", profile),
        ]);
        let verdict = judge(input(&["minimax_api"], &settings));
        assert_eq!(verdict.problems, [""; 0], "{profile}");
    }
}

#[test]
fn a_key_from_a_template_blocks_and_is_not_repeated() {
    let settings = env(&[("ANTHROPIC_API_KEY", "your-anthropic-key-here")]);
    let verdict = judge(input(&["anthropic_api"], &settings));
    assert!(!verdict.problems.is_empty());
    assert!(!has(&verdict.problems, "your-anthropic-key-here"));
}

#[test]
fn a_selected_lm_studio_has_to_serve() {
    let mut settings = env(&[
        ("LMSTUDIO_API_BASE", "http://host.docker.internal:1234/v1"),
        ("LMSTUDIO_MODEL", "qwen2.5-coder-7b-instruct"),
    ]);
    let broken = LocalModelResolution {
        warning: "could not reach LM Studio at http://host.docker.internal:1234/v1".to_owned(),
        ..LocalModelResolution::default()
    };
    let alone = judge(GateInput {
        lm_studio: Some(&broken),
        ..input(&["lmstudio_local"], &settings)
    });
    assert!(has(&alone.problems, "could not reach LM Studio"));

    settings.insert("ANTHROPIC_API_KEY".to_owned(), REAL_KEY.to_owned());
    let beside = judge(GateInput {
        lm_studio: Some(&broken),
        ..input(&["anthropic_api", "lmstudio_local"], &settings)
    });
    assert!(has(&beside.problems, "could not reach LM Studio"));

    let selected = LocalModelResolution {
        model: "llama-3.1-8b-instruct".to_owned(),
        changed: true,
        notice: "auto-selected the only loaded model".to_owned(),
        warning: String::new(),
    };
    settings.insert("LMSTUDIO_MODEL".to_owned(), selected.model.clone());
    let serving = judge(GateInput {
        lm_studio: Some(&selected),
        ..input(&["lmstudio_local"], &settings)
    });
    assert_eq!(serving.problems, [""; 0]);
}

#[test]
fn a_selected_ollama_has_to_serve_a_model_that_calls_tools() {
    let settings = env(&[
        ("OLLAMA_API_BASE", "http://host.docker.internal:11434"),
        ("OLLAMA_MODEL", "llama3.2"),
    ]);
    let resolved = LocalModelResolution::default();
    let judge_probe = |reachable, models: &[&str]| {
        let probe = OllamaProbe {
            reachable,
            tool_capable_models: models.iter().map(ToString::to_string).collect(),
        };
        judge(GateInput {
            ollama_probe: Some(&probe),
            ollama: Some(&resolved),
            ..input(&["ollama_local"], &settings)
        })
    };
    let silent = judge_probe(false, &[]);
    assert!(has(
        &silent.problems,
        "could not reach http://host.docker.internal:11434."
    ));
    let useless = judge_probe(true, &[]);
    assert!(has(&useless.problems, "no tool-capable models found"));
    assert_eq!(judge_probe(true, &["llama3.2"]).problems, [""; 0]);
}

#[test]
fn a_local_server_that_does_not_work_blocks_and_gives_no_warning() {
    let settings = env(&[("ANTHROPIC_API_KEY", REAL_KEY)]);
    let silent = OllamaProbe::default();
    let verdict = judge(GateInput {
        ollama_probe: Some(&silent),
        ..input(&["anthropic_api", "ollama_local"], &settings)
    });
    assert_eq!(verdict.problems.len(), 1);
    assert_eq!(verdict.warnings, [""; 0]);
}

#[test]
fn only_a_rejected_key_of_an_endpoint_blocks() {
    let settings = env(&[
        ("CUSTOM_OPENAI_API_BASE", "https://gateway.internal.corp/v1"),
        ("CUSTOM_OPENAI_API_KEY", "AbCdEfGhIjKlMnOpQrStUvWx"),
        ("CUSTOM_OPENAI_MODEL", "gpt-4o-mini"),
    ]);
    let answered = |status, models: &[&str]| EndpointProbe::Answered {
        status,
        models: models.iter().map(ToString::to_string).collect(),
    };
    let refused = Error::new("dial tcp: connection refused");
    for (probe, problems, warning) in [
        (answered(401, &[]), 1, ""),
        (answered(403, &[]), 1, ""),
        (answered(404, &[]), 0, "answered HTTP 404 on /models"),
        (
            EndpointProbe::Unreachable(Some(refused)),
            0,
            "from this host (dial tcp: connection refused)",
        ),
        (
            answered(200, &["other-model"]),
            0,
            "\"gpt-4o-mini\" is not in the endpoint's model list (other-model)",
        ),
        (answered(200, &["gpt-4o-mini"]), 0, ""),
        (answered(200, &[]), 0, ""),
    ] {
        let verdict = judge(GateInput {
            custom: Some(&probe),
            ..input(&["custom_openai_api"], &settings)
        });
        assert_eq!(verdict.problems.len(), problems, "{probe:?}");
        if problems > 0 {
            assert!(has(&verdict.problems, "entered CUSTOM_OPENAI_API_KEY"));
        }
        assert_eq!(verdict.warnings.len(), usize::from(!warning.is_empty()));
        assert!(warning.is_empty() || has(&verdict.warnings, warning));
    }
}

#[test]
fn the_probe_sends_the_key_and_reads_the_models() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    let server = serve(move |request| {
        let key = request.headers.iter();
        let mut key = key.filter(|(name, _)| name.eq_ignore_ascii_case("authorization"));
        let key = key.next().map(|(_, value)| value.clone());
        log.lock().unwrap().push((request.line.clone(), key));
        reply(200, r#"{"data":[{"id":"gpt-4o-mini"}]}"#)
    });
    let probe = probe_openai_endpoint(&format!("{server}/v1"), " secret-key-value ");
    assert_eq!(
        probe,
        EndpointProbe::Answered {
            status: 200,
            models: vec!["gpt-4o-mini".to_owned()]
        }
    );
    let seen = seen.lock().unwrap();
    let key = Some("Bearer secret-key-value".to_owned());
    assert_eq!(*seen, [("GET /v1/models HTTP/1.1".to_owned(), key)]);
}

#[test]
fn a_rejected_key_is_an_answer() {
    let server = serve(|_| reply(401, ""));
    let probe = probe_openai_endpoint(&format!("{server}/v1"), "bad-key");
    let models = Vec::new();
    assert_eq!(
        probe,
        EndpointProbe::Answered {
            status: 401,
            models
        }
    );
}
