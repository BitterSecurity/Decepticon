use serde::Deserialize;

use super::super::role_coverage::ROLE_MODEL_CATALOG;
use super::*;

/// What the Go launcher said about one configuration. Cases after the first
/// list only the problems that differ from an empty configuration's.
#[derive(Deserialize)]
struct Golden {
    env: Env,
    auth: String,
    keys: String,
    coverage: String,
    usable: Vec<String>,
    problems: BTreeMap<String, String>,
}

#[cfg(unix)]
#[test]
fn judgments_match_the_go_launcher() {
    let mut vars = TestEnv::lock();
    vars.set_home(Path::new("/decepticon-golden-home"));
    let cases = include_str!("../../../../tests/golden/config/providers.json");
    let cases: Vec<Golden> = serde_json::from_str(cases).unwrap();
    let text = |result: Result<()>| result.err().map(|err| err.to_string()).unwrap_or_default();
    for case in &cases {
        let config = &case.env;
        assert_eq!(text(validate_auth(config)), case.auth, "{config:?}");
        assert_eq!(text(validate_api_keys(config)), case.keys, "{config:?}");
        let coverage = profile_coverage_problem(config, "").unwrap_or_default();
        assert_eq!(coverage, case.coverage, "{config:?}");
        assert_eq!(usable_providers(config, ""), case.usable, "{config:?}");
        for (method, unset) in &cases[0].problems {
            let want = case.problems.get(method).unwrap_or(unset);
            let got = provider_problem(config, "", method).unwrap_or_default();
            assert_eq!(&got, want, "{method}: {config:?}");
        }
    }
}

struct Homes {
    empty: tempfile::TempDir,
    full: tempfile::TempDir,
}

impl Homes {
    fn new() -> Self {
        let full = tempfile::tempdir().unwrap();
        for (rel, content) in [
            (
                ".claude/.credentials.json",
                r#"{"claudeAiOauth":{"accessToken":"tok"}}"#,
            ),
            (".codex/auth.json", r#"{"tokens":{"access_token":"tok"}}"#),
            (
                ".grok/auth.json",
                r#"{"https://auth.x.ai::b1a00492-073a-47ea-816f-4c329264a828":{"key":"tok"}}"#,
            ),
            (".config/gemini/tokens.json", r#"{"access_token":"tok"}"#),
            ("sa.json", r#"{"type":"service_account"}"#),
        ] {
            write_home_file(full.path(), rel, content);
        }
        Self {
            empty: tempfile::tempdir().unwrap(),
            full,
        }
    }

    /// Checks `name`'s pairs against a home without and with credentials.
    fn check(&self, name: &str, pairs: &[(&str, &str)], in_empty: bool, in_full: bool) {
        let config = env(pairs);
        for (home, want) in [(&self.empty, in_empty), (&self.full, in_full)] {
            let home = home.path().to_str().unwrap();
            let got = has_usable_provider(&config, home);
            assert_eq!(got, want, "{name}: {:?}", usable_providers(&config, home));
        }
    }

    fn always(&self, name: &str, pairs: &[(&str, &str)], want: bool) {
        self.check(name, pairs, want, want);
    }
}

#[test]
fn single_keys() {
    let homes = Homes::new();
    homes.always("empty env", &[], false);
    let placeholders = [
        ("ANTHROPIC_API_KEY", "your-anthropic-key-here"),
        ("OPENAI_API_KEY", "sk-your-openai-key-here"),
    ];
    homes.always("placeholder keys only", &placeholders, false);
    for (name, key, want) in [
        ("ANTHROPIC_API_KEY", REAL_ANTHROPIC_KEY, true),
        ("ANTHROPIC_API_KEY", "sk-ant-short", false),
        ("OPENCODE_API_KEY", "oc_sk_AbCdEfGhIjKlMnOpQrSt", true),
        ("OPENCODE_GO_API_KEY", "oc_sk_AbCdEfGhIjKlMnOpQrSt", true),
        ("CEREBRAS_API_KEY", "csk-AbCdEfGhIjKlMnOpQrStUvWx", true),
        ("GITHUB_TOKEN", "github_pat_AbCdEfGhIjKlMnOpQrStUv", true),
    ] {
        homes.always(name, &[(name, key)], want);
    }
}

#[test]
fn local_providers() {
    let homes = Homes::new();
    let lmstudio = ("LMSTUDIO_API_BASE", "http://host.docker.internal:1234/v1");
    let ollama = ("OLLAMA_API_BASE", "http://host.docker.internal:11434");
    let llamacpp = ("LLAMACPP_API_BASE", "http://host.docker.internal:8080/v1");
    let model = ("LMSTUDIO_MODEL", "qwen2.5-coder-7b-instruct");
    homes.always("lmstudio", &[lmstudio, model], true);
    let model = ("LMSTUDIO_MODEL", "your-lmstudio-model-here");
    homes.always("lmstudio placeholder", &[lmstudio, model], false);
    homes.always("ollama base only", &[ollama], true);
    let model = ("OLLAMA_MODEL", "your-ollama-model-here");
    homes.always("ollama placeholder", &[ollama, model], false);
    let model = ("LLAMACPP_MODEL", "qwen3-coder");
    homes.always("llamacpp", &[llamacpp, model], true);
    for (key, want) in [(REAL_KEY, true), ("your-ollama-cloud-key-here", false)] {
        let cloud = [
            ("OLLAMA_CLOUD_API_BASE", "https://api.ollama.com/v1"),
            ("OLLAMA_CLOUD_API_KEY", key),
            ("OLLAMA_CLOUD_MODEL", "llama3.3:70b"),
        ];
        homes.always("ollama cloud", &cloud, want);
    }
}

#[test]
fn gateways_need_every_field() {
    let homes = Homes::new();
    for (base, want) in [
        ("https://gateway.internal.corp/v1", true),
        ("your-custom-openai-base-here", false),
    ] {
        let custom = [
            ("CUSTOM_OPENAI_API_BASE", base),
            ("CUSTOM_OPENAI_API_KEY", REAL_KEY),
            ("CUSTOM_OPENAI_MODEL", "gpt-4o-mini"),
        ];
        homes.always("custom", &custom, want);
    }
    let gateway = [
        (
            "OPENAI_COMPAT_GATEWAY_API_BASE",
            "https://gw.internal.corp/v1",
        ),
        ("OPENAI_COMPAT_GATEWAY_API_KEY", REAL_KEY),
        ("OPENAI_COMPAT_GATEWAY_MODEL", "some-model"),
    ];
    homes.always("gateway", &gateway, true);
    homes.always("gateway without model", &gateway[..2], false);
    let azure = ("AZURE_API_KEY", LONG_KEY);
    homes.always("azure key only", &[azure], false);
    for (base, want) in [
        ("https://your-resource-here.openai.azure.com", false),
        ("https://<resource>.openai.azure.com", false),
        ("https://my-resource.openai.azure.com", true),
    ] {
        homes.always(base, &[azure, ("AZURE_API_BASE", base)], want);
    }
    let base = ("AZURE_API_BASE", "https://my-resource.openai.azure.com");
    let version = ("AZURE_API_VERSION", "your-api-version-here");
    homes.always("azure version", &[azure, base, version], false);
    let cloudflare = ("CLOUDFLARE_AI_GATEWAY_API_KEY", REAL_KEY);
    homes.always("cloudflare key only", &[cloudflare], false);
    for (base, want) in [
        ("https://gateway.ai.cloudflare.com/v1/acct/gw", true),
        ("your-cloudflare-gateway-base-here", false),
    ] {
        let base = ("CLOUDFLARE_AI_GATEWAY_API_BASE", base);
        homes.always("cloudflare", &[cloudflare, base], want);
    }
}

#[test]
fn cloud_credentials() {
    let homes = Homes::new();
    let file = homes.full.path().join("sa.json").display().to_string();
    let missing = homes.full.path().join("nope.json").display().to_string();
    for (file, project, want) in [
        (&file, "your-gcp-project-here", false),
        (&file, "my-gcp-project", true),
        (&missing, "my-gcp-project", false),
    ] {
        let vertex = [
            ("GOOGLE_APPLICATION_CREDENTIALS", file.as_str()),
            ("VERTEXAI_PROJECT", project),
            ("VERTEXAI_LOCATION", "us-central1"),
        ];
        homes.always("vertex", &vertex, want);
    }
    for (id, secret, want) in [
        ("AKIAIOSFODNN7ABCDEFG", SECRET_40, true),
        ("ASIAIOSFODNN7ABCDEFG", SECRET_40, true),
        ("AKIAIOSFODNN7ABCDEFG", "too-short", false),
        (
            "AKIAIOSFODNN7ABCDEFG",
            "your-aws-secret-access-key-here-0123456789",
            false,
        ),
    ] {
        let bedrock = [("AWS_ACCESS_KEY_ID", id), ("AWS_SECRET_ACCESS_KEY", secret)];
        homes.always("bedrock", &bedrock, want);
    }
}

#[test]
fn oauth_needs_more_than_the_toggle() {
    let homes = Homes::new();
    let claude = ("DECEPTICON_AUTH_CLAUDE_CODE", "true");
    homes.check("claude", &[claude], false, true);
    let token = (
        "ANTHROPIC_OAUTH_TOKEN",
        "sk-ant-oat01-AbCdEfGhIjKlMnOpQrStUvWx",
    );
    homes.always("claude setup token", &[claude, token], true);
    let token = ("ANTHROPIC_OAUTH_TOKEN", "your-claude-token-here");
    homes.check("claude placeholder", &[claude, token], false, true);
    let chatgpt = ("DECEPTICON_AUTH_CHATGPT", "true");
    homes.check("chatgpt", &[chatgpt], false, true);
    homes.check("grok", &[("DECEPTICON_AUTH_GROK", "true")], false, true);
    let gemini = ("DECEPTICON_AUTH_GEMINI", "true");
    homes.check("gemini", &[gemini], false, true);
    let cookies = ("GEMINI_SESSION_COOKIES", "your-gemini-cookies-here");
    homes.check("gemini placeholder", &[gemini, cookies], false, true);
    let cookies = ("GEMINI_SESSION_COOKIES", "NID=abc; __Secure-1PSID=def");
    homes.always("gemini cookie", &[gemini, cookies], true);
    homes.always("gemini cookie without toggle", &[cookies], false);
    let copilot = [
        ("DECEPTICON_AUTH_COPILOT", "true"),
        ("COPILOT_REFRESH_TOKEN", "your-copilot-token-here"),
    ];
    homes.always("copilot placeholder", &copilot, false);
}

#[test]
fn catalog_matches_the_runtime() {
    let runtime = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../runtime/quantum-agent/role_model_catalog.json");
    assert_eq!(
        ROLE_MODEL_CATALOG,
        std::fs::read_to_string(runtime).unwrap()
    );
}

const MINIMAX: (&str, &str) = ("MINIMAX_API_KEY", "eyJ-shaped-or-not-just-long-enough");

#[test]
fn minimax_covers_every_profile() {
    let (home, _vars) = temp_home();
    let home = home.path().to_str().unwrap();
    for profile in ["eco", "test", "max"] {
        let config = env(&[
            MINIMAX,
            ("DECEPTICON_AUTH_PRIORITY", "minimax_api"),
            ("DECEPTICON_MODEL_PROFILE", profile),
        ]);
        assert_eq!(profile_coverage_problem(&config, home), None);
        validate_auth(&config).unwrap();
    }
    let both = env(&[
        MINIMAX,
        ("OPENAI_API_KEY", "sk-realkeythatislongenough"),
        ("DECEPTICON_AUTH_PRIORITY", "minimax_api,openai_api"),
    ]);
    assert_eq!(profile_coverage_problem(&both, home), None);
}

#[test]
fn an_unlisted_key_does_not_cover_a_tier() {
    let home = tempfile::tempdir().unwrap();
    let config = env(&[
        ("MISTRAL_API_KEY", "mistral-key-long-enough"),
        ("OPENAI_API_KEY", "sk-realkeythatislongenough"),
        ("DECEPTICON_AUTH_PRIORITY", "mistral_api"),
        ("DECEPTICON_MODEL_PROFILE", "eco"),
    ]);
    let problem = profile_coverage_problem(&config, home.path().to_str().unwrap()).unwrap();
    assert!(problem.contains("low"), "{problem}");
    assert!(!problem.contains("long-enough"), "{problem}");
}

#[test]
fn a_gateway_needs_a_model_for_each_tier() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path().to_str().unwrap();
    let mut config = env(&[
        (
            "OPENAI_COMPAT_GATEWAY_API_BASE",
            "https://gw.internal.corp/v1",
        ),
        ("OPENAI_COMPAT_GATEWAY_API_KEY", REAL_KEY),
        ("OPENAI_COMPAT_GATEWAY_MODEL_HIGH", "high-only"),
        ("DECEPTICON_AUTH_PRIORITY", "openai_compat_gateway_api"),
        ("DECEPTICON_MODEL_PROFILE", "eco"),
    ]);
    let problem = profile_coverage_problem(&config, home).unwrap();
    assert!(problem.contains("low"), "{problem}");
    config.insert("OPENAI_COMPAT_GATEWAY_MODEL".into(), "shared-model".into());
    assert_eq!(profile_coverage_problem(&config, home), None);
}
