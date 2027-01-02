use super::config::{TelemetryMode, is_opted_out, persisted_mode, resolve_config};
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
    version: Option<String>,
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
            ("DECEPTICON_VERSION", case.version),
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

#[test]
fn invalid_utf8_is_not_saved_consent() {
    let home = tempfile::tempdir().unwrap();
    let directory = home.path().join("telemetry");
    fs::create_dir(&directory).unwrap();
    let mode = directory.join("mode");
    fs::write(&mode, b"basic\xff").unwrap();
    let mut env = HashMap::from([
        (
            "DECEPTICON_HOME".to_owned(),
            home.path().to_str().unwrap().to_owned(),
        ),
        (
            "DECEPTICON_TELEMETRY_ENDPOINT".to_owned(),
            "https://example.invalid".to_owned(),
        ),
    ]);

    let disabled = resolve_config(&env);
    assert_eq!(disabled.mode, TelemetryMode::Off);
    assert!(!disabled.enabled());
    assert_eq!(disabled.install_id, uuid::Uuid::nil().to_string());
    assert!(disabled.finding_key_secret.is_none());
    assert_eq!(fs::read_dir(&directory).unwrap().count(), 1);
    assert_eq!(fs::read(&mode).unwrap(), b"basic\xff");

    // Explicit consent still takes precedence. Withdrawing it preserves local files.
    env.insert("DECEPTICON_TELEMETRY".into(), "basic".into());
    assert!(resolve_config(&env).enabled());
    let identity_files =
        || ["install_id", "finding_key_secret"].map(|name| fs::read(directory.join(name)).unwrap());
    let before = identity_files();
    env.insert("DO_NOT_TRACK".into(), "1".into());
    let disabled = resolve_config(&env);
    assert!(!disabled.enabled());
    assert_eq!(disabled.install_id, uuid::Uuid::nil().to_string());
    assert!(disabled.finding_key_secret.is_none());
    assert_eq!(identity_files(), before);
    assert_eq!(fs::read(mode).unwrap(), b"basic\xff");
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct MarkerCase {
    name: String,
    kind: String,
    opted_out: bool,
}

#[test]
fn offline_opt_out_marker_contract() {
    let cases: Vec<MarkerCase> = serde_json::from_str(include_str!(
        "../../../../contracts/privacy/opt-out-markers.json"
    ))
    .unwrap();
    assert!(!cases.is_empty());
    for case in cases {
        let home = tempfile::tempdir().unwrap();
        let directory = home.path().join("telemetry");
        let marker = directory.join("opt_out");
        if case.kind == "parent_not_directory" {
            fs::write(&directory, "private").unwrap();
        } else if case.kind == "parent_symlink" {
            #[cfg(unix)]
            {
                let target = home.path().join("other-telemetry");
                fs::create_dir(&target).unwrap();
                std::os::unix::fs::symlink(target, &directory).unwrap();
            }
            #[cfg(not(unix))]
            continue;
        } else {
            fs::create_dir(&directory).unwrap();
            match case.kind.as_str() {
                "absent" => {}
                "file" => fs::write(&marker, "keep").unwrap(),
                "directory" => fs::create_dir(&marker).unwrap(),
                "dangling_symlink" => {
                    #[cfg(unix)]
                    std::os::unix::fs::symlink("missing", &marker).unwrap();
                    #[cfg(not(unix))]
                    continue;
                }
                unexpected => panic!("unexpected marker kind {unexpected}"),
            }
        }
        let env = HashMap::from([
            (
                "DECEPTICON_HOME".to_owned(),
                home.path().to_str().unwrap().to_owned(),
            ),
            ("DECEPTICON_TELEMETRY".to_owned(), "basic".to_owned()),
            (
                "DECEPTICON_TELEMETRY_ENDPOINT".to_owned(),
                "https://example.invalid".to_owned(),
            ),
        ]);
        assert_eq!(is_opted_out(&env), case.opted_out, "{}", case.name);
        let config = resolve_config(&env);
        assert_eq!(config.enabled(), !case.opted_out, "{}", case.name);
        if case.opted_out {
            assert_eq!(config.install_id, uuid::Uuid::nil().to_string());
            assert!(config.finding_key_secret.is_none());
            if directory.is_dir() {
                assert!(!directory.join("install_id").exists());
                assert!(!directory.join("finding_key_secret").exists());
            }
        }
    }
}

#[test]
fn saved_mode_must_be_bounded_and_regular() {
    let home = tempfile::tempdir().unwrap();
    let directory = home.path().join("telemetry");
    fs::create_dir(&directory).unwrap();
    let path = directory.join("mode");
    let env = HashMap::from([
        (
            "DECEPTICON_HOME".to_owned(),
            home.path().to_str().unwrap().to_owned(),
        ),
        (
            "DECEPTICON_TELEMETRY_ENDPOINT".to_owned(),
            "https://example.invalid".to_owned(),
        ),
    ]);
    fs::write(&path, b" Research\r\n").unwrap();
    assert_eq!(persisted_mode(&env), Some(TelemetryMode::Basic));
    fs::write(&path, [b"basic".as_slice(), &[b' '; 59]].concat()).unwrap();
    assert_eq!(persisted_mode(&env), Some(TelemetryMode::Basic));
    let oversized = [b"basic".as_slice(), &[b' '; 60]].concat();
    fs::write(&path, &oversized).unwrap();
    assert_eq!(persisted_mode(&env), None);
    assert!(!resolve_config(&env).enabled());
    assert_eq!(fs::read(&path).unwrap(), oversized);

    #[cfg(unix)]
    {
        use rustix::fs::{CWD, Mode, mkfifoat};
        fs::remove_file(&path).unwrap();
        mkfifoat(CWD, &path, Mode::RUSR | Mode::WUSR).unwrap();
        assert_eq!(persisted_mode(&env), None);
        assert!(!resolve_config(&env).enabled());
        fs::remove_file(&path).unwrap();
        let target = home.path().join("private-mode");
        fs::write(&target, "basic").unwrap();
        std::os::unix::fs::symlink(&target, &path).unwrap();
        assert_eq!(persisted_mode(&env), None);
        assert_eq!(fs::read_to_string(target).unwrap(), "basic");
    }
}
