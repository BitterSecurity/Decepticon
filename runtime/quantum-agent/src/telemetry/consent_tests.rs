use super::config::{TelemetryMode, resolve_config};
use std::collections::HashMap;
use std::fs;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    name: String,
    choice: Option<String>,
    endpoint: Option<String>,
    dnt: Option<String>,
    benchmark: Option<String>,
    saved: Option<String>,
    #[serde(default)]
    opt_out: bool,
    mode: String,
    enabled: bool,
}

#[test]
fn offline_consent() {
    let cases: Vec<Case> =
        serde_json::from_str(include_str!("../../../../contracts/privacy/consent.json")).unwrap();
    assert!(!cases.is_empty());
    for case in cases {
        let home = tempfile::tempdir().unwrap();
        let directory = home.path().join("telemetry");
        let mut env = HashMap::from([(
            "DECEPTICON_HOME".to_owned(),
            home.path().to_str().unwrap().to_owned(),
        )]);
        for (key, value) in [
            ("DECEPTICON_TELEMETRY", case.choice),
            ("DECEPTICON_TELEMETRY_ENDPOINT", case.endpoint),
            ("DO_NOT_TRACK", case.dnt),
            ("BENCHMARK_MODE", case.benchmark),
        ] {
            if let Some(value) = value {
                env.insert(key.to_owned(), value);
            }
        }
        if case.saved.is_some() || case.opt_out {
            fs::create_dir(&directory).unwrap();
        }
        if let Some(saved) = case.saved {
            fs::write(directory.join("mode"), saved).unwrap();
        }
        if case.opt_out {
            fs::write(directory.join("opt_out"), "").unwrap();
        }
        let config = resolve_config(&env);
        let mode = match config.mode {
            TelemetryMode::Off => "off",
            TelemetryMode::Basic => "basic",
        };
        assert_eq!(mode, case.mode, "{}", case.name);
        assert_eq!(config.enabled(), case.enabled, "{}", case.name);
        if !config.enabled() {
            assert_eq!(
                config.install_id,
                uuid::Uuid::nil().to_string(),
                "{}",
                case.name
            );
            assert!(config.finding_key_secret.is_none(), "{}", case.name);
            for file in ["install_id", "finding_key_secret"] {
                assert!(!directory.join(file).exists(), "{}: {file}", case.name);
            }
        }
    }
}
