use super::*;

#[test]
fn placeholders_are_recognized() {
    for value in [
        "",
        "   ",
        "none",
        "NULL",
        "-",
        "n/a",
        "N/A",
        "na",
        "todo",
        "replace_me",
        "your-anthropic-key-here",
        "your-lmstudio-model-here",
        "your-model",
        "some-model-here",
        "__MODEL__",
        "lm_studio/__MODEL__",
        "<model-id>",
        "https://<resource>.openai.azure.com",
        "placeholder-key",
        "not-used",
        "not_used",
        "dummy-key",
        "fake-model",
        "https://gateway.example.com/v1",
        "changeme",
        "replace-me-please",
        "Your-Custom-OpenAI-Key-Here",
    ] {
        assert!(is_placeholder(value), "{value:?}");
    }
    for value in [
        "sk-ant-api03-real-key",
        "qwen2.5-coder-7b-instruct",
        "llama3.2",
        "http://host.docker.internal:1234/v1",
        "http://host.docker.internal:11434",
        "lm-studio",
        "gpt-4o-mini",
        "none-of-your-business-model",
        "a____b",
        "<>",
    ] {
        assert!(!is_placeholder(value), "{value:?}");
    }
}

#[test]
fn api_keys_need_one_real_value() {
    let mut keys = env(&[
        ("ANTHROPIC_API_KEY", "your-anthropic-key-here"),
        ("OPENAI_API_KEY", "your-openai-key-here"),
    ]);
    assert!(validate_api_keys(&keys).is_err());
    keys.insert(
        "ANTHROPIC_API_KEY".into(),
        "sk-ant-api03-realkeythatislongenough".into(),
    );
    validate_api_keys(&keys).unwrap();
    assert!(validate_api_keys(&Env::new()).is_err());
}

#[test]
fn api_keys_with_a_bad_format_are_rejected() {
    const WRONG: &str = "sk-wrongprefix-key-long-enough-here";
    for (name, key) in [
        ("ANTHROPIC_API_KEY", "no-prefix-key-of-decent-length"),
        ("OPENAI_API_KEY", "sk-short"),
        ("GEMINI_API_KEY", WRONG),
        ("OPENROUTER_API_KEY", WRONG),
        ("NVIDIA_API_KEY", WRONG),
    ] {
        assert!(validate_api_keys(&env(&[(name, key)])).is_err(), "{name}");
    }
}

#[test]
fn api_keys_of_every_provider_are_accepted() {
    for (name, key) in [
        ("OPENROUTER_API_KEY", "sk-or-realkeythatislongenough"),
        ("NVIDIA_API_KEY", "nvapi-realkeythatislongenough"),
        ("GEMINI_API_KEY", "AIzaSyrealkeythatislongenough"),
        (
            "GEMINI_API_KEY",
            "AQ.abcdefghijklmnopqrstuvwxyz0123456789abcd",
        ),
        ("DEEPSEEK_API_KEY", "sk-realkeythatislongenough"),
        ("XAI_API_KEY", "xai-realkeythatislongenough"),
        ("MISTRAL_API_KEY", "any-shape-key-of-sufficient-length"),
        ("MINIMAX_API_KEY", "eyJ-shaped-or-not-just-long-enough"),
    ] {
        validate_api_keys(&env(&[(name, key)])).unwrap();
    }
}

#[test]
fn oauth_subscriptions_accept_a_token_or_a_file() {
    for (toggle, token, dir, max) in [
        (
            "DECEPTICON_AUTH_GEMINI",
            "GEMINI_SESSION_COOKIES",
            "gemini",
            true,
        ),
        (
            "DECEPTICON_AUTH_COPILOT",
            "COPILOT_REFRESH_TOKEN",
            "copilot",
            false,
        ),
        ("DECEPTICON_AUTH_GROK", "GROK_SESSION_TOKEN", "grok", true),
        (
            "DECEPTICON_AUTH_PERPLEXITY",
            "PERPLEXITY_SESSION_TOKEN",
            "perplexity",
            true,
        ),
    ] {
        let (home, _vars) = temp_home();
        let mut config = env(&[(toggle, "true")]);
        assert!(validate_auth(&config).is_err(), "{toggle}: no credential");
        if max {
            config.insert("DECEPTICON_MODEL_PROFILE".into(), "max".into());
        }
        let mut with_token = config.clone();
        with_token.insert(token.into(), "anything-not-empty".into());
        validate_auth(&with_token).unwrap();
        let file = format!(".config/{dir}/tokens.json");
        write_home_file(home.path(), &file, r#"{"access_token":"tok"}"#);
        validate_auth(&config).unwrap();
    }
}

#[test]
fn chatgpt_needs_its_credential_file() {
    let (home, _vars) = temp_home();
    let config = env(&[("DECEPTICON_AUTH_CHATGPT", "true")]);
    assert!(validate_auth(&config).is_err());
    let body = r#"{"tokens":{"access_token":"tok"}}"#;
    write_home_file(home.path(), ".codex/auth.json", body);
    validate_auth(&config).unwrap();
}

#[test]
fn grok_cli_credentials_are_enough() {
    let (home, _vars) = temp_home();
    let body = r#"{"https://auth.x.ai::b1a00492-073a-47ea-816f-4c329264a828":{"key":"tok"}}"#;
    write_home_file(home.path(), ".grok/auth.json", body);
    let config = env(&[
        ("DECEPTICON_AUTH_GROK", "true"),
        ("DECEPTICON_MODEL_PROFILE", "max"),
    ]);
    validate_auth(&config).unwrap();
}

#[test]
fn local_ollama_needs_no_key() {
    let (_home, _vars) = temp_home();
    let base = ("OLLAMA_API_BASE", "http://host.docker.internal:11434");
    let priority = ("DECEPTICON_AUTH_PRIORITY", "ollama_local");
    validate_auth(&env(&[priority, base])).unwrap();
    validate_auth(&env(&[base])).unwrap();
    let err = validate_auth(&env(&[priority])).unwrap_err();
    assert!(err.to_string().contains("OLLAMA_API_BASE"), "{err}");
}

#[test]
fn claude_credentials_file_formats() {
    let (home, _vars) = temp_home();
    let config = env(&[("DECEPTICON_AUTH_CLAUDE_CODE", "true")]);
    assert!(validate_auth(&config).is_err(), "missing file");
    let check = |content: &str| {
        write_home_file(home.path(), ".claude/.credentials.json", content);
        validate_auth(&config)
    };
    check("not-json").unwrap_err();
    check("{}").unwrap_err();
    check("null").unwrap_err();
    check(r#"{"claudeAiOauth":{"accessToken":"sk-ant-oat01-test-token-of-sufficient-length"}}"#)
        .unwrap();
    check(r#"{"accessToken":"sk-ant-oat01-legacy-token"}"#).unwrap();
    check(r#"{"oauthToken":"sk-ant-oat01-emulator-token"}"#).unwrap();
}

#[test]
fn a_missing_oauth_file_falls_back_to_an_api_key() {
    let (_home, _vars) = temp_home();
    let config = env(&[
        ("DECEPTICON_AUTH_CLAUDE_CODE", "true"),
        ("ANTHROPIC_API_KEY", "sk-ant-api03-realkeythatislongenough"),
    ]);
    validate_auth(&config).unwrap();
}

#[test]
fn nothing_configured_is_an_error() {
    let (_home, _vars) = temp_home();
    let config = env(&[("ANTHROPIC_API_KEY", "your-anthropic-key-here")]);
    assert!(validate_auth(&config).is_err());
}

#[test]
fn startup_accepts_every_provider_onboarding_accepts() {
    let (_home, _vars) = temp_home();
    let accepted: [&[(&str, &str)]; 7] = [
        &[
            ("LMSTUDIO_API_BASE", "http://host.docker.internal:1234/v1"),
            ("LMSTUDIO_MODEL", "qwen2.5-coder-7b-instruct"),
        ],
        &[
            ("OLLAMA_CLOUD_API_BASE", "https://api.ollama.com/v1"),
            ("OLLAMA_CLOUD_API_KEY", REAL_KEY),
            ("OLLAMA_CLOUD_MODEL", "llama3.3:70b"),
        ],
        &[
            ("CUSTOM_OPENAI_API_BASE", "https://gateway.internal.corp/v1"),
            ("CUSTOM_OPENAI_API_KEY", REAL_KEY),
            ("CUSTOM_OPENAI_MODEL", "gpt-4o-mini"),
        ],
        &[
            ("LLAMACPP_API_BASE", "http://host.docker.internal:8080/v1"),
            ("LLAMACPP_MODEL", "qwen3-coder"),
        ],
        &[
            (
                "OPENAI_COMPAT_GATEWAY_API_BASE",
                "https://gw.internal.corp/v1",
            ),
            ("OPENAI_COMPAT_GATEWAY_API_KEY", REAL_KEY),
            ("OPENAI_COMPAT_GATEWAY_MODEL", "some-model"),
        ],
        &[("CEREBRAS_API_KEY", "csk-AbCdEfGhIjKlMnOpQrStUvWx")],
        &[
            ("AWS_ACCESS_KEY_ID", "AKIAIOSFODNN7ABCDEFG"),
            ("AWS_SECRET_ACCESS_KEY", SECRET_40),
        ],
    ];
    for config in accepted {
        validate_auth(&env(config)).unwrap();
    }
    let rejected: [&[(&str, &str)]; 3] = [
        &[("AZURE_API_KEY", LONG_KEY)],
        &[
            ("DECEPTICON_AUTH_GROK", "true"),
            ("GROK_SESSION_TOKEN", "your-grok-token-here"),
        ],
        &[
            ("LMSTUDIO_API_BASE", "http://host.docker.internal:1234/v1"),
            ("LMSTUDIO_MODEL", "your-lmstudio-model-here"),
        ],
    ];
    for config in rejected {
        assert!(validate_auth(&env(config)).is_err(), "{config:?}");
    }
    let chosen = env(&[
        ("DECEPTICON_AUTH_PRIORITY", "azure_api"),
        ("AZURE_API_KEY", LONG_KEY),
    ]);
    let err = validate_auth(&chosen).unwrap_err();
    assert!(err.to_string().contains("AZURE_API_BASE"), "{err}");
}
